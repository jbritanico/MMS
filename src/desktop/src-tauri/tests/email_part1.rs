// MMS email notifications, Part 1 -- automatic checks (test-only file, e2e/EMAIL_TESTS_BRIEF.md).
//
// lib.rs is compiled into this test with include!, so the real #[tauri::command] functions run
// unchanged, on a private copy of the clean starting database:
//     <repo>/e2e/run/assets.start.db  ->  <repo>/e2e/run/email/assets.db
// The real src-tauri/assets.db is never opened (size, modified time and SHA-256 checked before
// and after). NO EMAIL IS EVER SENT: Mail mode is set to "Dry run" and the outbox is paused
// before the first action; send_email / process_one / start_outbox_worker /
// send_test_connection_email are never called, and nothing here reads or changes the client
// secret in Windows Credential Manager.
//
// Two tests, run one after the other in SEPARATE processes (the app caches one database
// connection per process, so the second run is a real "restart" for checklist item 43):
//   cargo test --test email_part1 email_part1_main -- --ignored --nocapture
//   cargo test --test email_part1 email_part1_restart -- --ignored --nocapture
// main writes <repo>/e2e/run/email/main_results.json; restart adds its checks and writes
// <repo>/e2e/results/email_part1.csv.
//
// One report walks submit -> edit -> endorse -> reminders -> MOC -> decisions -> assign ->
// verify -> revoke MOC -> close, then the template workflow. Each step function is named after
// the checklist item it proves; checks are soft (recorded, the run continues).
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unused_must_use)]
include!("../src/lib.rs");

use std::collections::BTreeMap;
use std::path::PathBuf;

// ---------------------------------------------------------------- names in the test database

const ADMIN: &str = "Jess Britanico";
const SUG: &str = "Suganya Rajendran"; // Operator
const ABD: &str = "Abdulla Qais"; // Job Supervisor
const DIS: &str = "Disantha Perera"; // Maintenance Supervisor
const KAM: &str = "Kamil Shahzad"; // Maintenance Manager / FSM

const ADMIN_EMAIL: &str = "jbritanico@sprint-ae.com";
const SUG_EMAIL: &str = "suganya@sprint-ae.com";
const ABD_EMAIL: &str = "aqais@sprint-ae.com";
const DIS_EMAIL: &str = "dperera@sprint-ae.com";
const KAM_EMAIL: &str = "kshahsad@sprint-ae.com";

// Test-only users added through the app's own create_app_user (fictitious mailboxes; Dry run).
const JS_PK: (&str, &str, &str, Option<&str>) = ("Test JS Pakistan", "mms-e2e-js-pk@sprint-ae.com", "Job Supervisor", Some("PAKISTAN"));
const JS_UAE: (&str, &str, &str, Option<&str>) = ("Test JS UAE", "mms-e2e-js-uae@sprint-ae.com", "Job Supervisor", Some("UAE"));
const FSM_PK: (&str, &str, &str, Option<&str>) = ("Test FSM Pakistan", "mms-e2e-fsm-pk@sprint-ae.com", "Maintenance Manager / FSM", Some("PAKISTAN"));
const FSM_UAE: (&str, &str, &str, Option<&str>) = ("Test FSM UAE", "mms-e2e-fsm-uae@sprint-ae.com", "Maintenance Manager / FSM", Some("UAE"));
const FSM_OFF: (&str, &str, &str, Option<&str>) = ("Test FSM Inactive", "mms-e2e-fsm-off@sprint-ae.com", "Maintenance Manager / FSM", None);
const RSDM: (&str, &str, &str, Option<&str>) = ("Test RSDM", "mms-e2e-rsdm@sprint-ae.com", "Regional Maintenance Manager / RSDM", None);

const FIXTURE_TO: &str = "e2e.fixture@example.invalid";
const ACTION_TAKEN: &str = "Ball valve seat replaced and function tested (e2e test).";

// ---------------------------------------------------------------- recording

#[derive(Serialize, Deserialize, Clone, Default)]
struct Check {
    label: String,
    ok: bool,
    detail: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Item {
    item: String,
    checks: Vec<Check>,
    evidence: Vec<String>,
    notes: Vec<String>,
    blocked: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Run {
    items: Vec<Item>,
    real_db_size: u64,
    real_db_modified: String,
    real_db_sha256: String,
    fixture_t5_id: i64,
    fixture_t5_next_attempt_at: String,
    warn_lines_before: usize,
    warn_lines_after: usize,
}

impl Run {
    fn it(&mut self, item: &str) -> &mut Item {
        if let Some(i) = self.items.iter().position(|x| x.item == item) {
            return &mut self.items[i];
        }
        self.items.push(Item { item: item.to_string(), ..Default::default() });
        self.items.last_mut().unwrap()
    }
    fn ok(&mut self, item: &str, label: &str, cond: bool, detail: impl Into<String>) -> bool {
        let detail = detail.into();
        println!("  [{}] {} {}{}", item, if cond { "ok  " } else { "FAIL" }, label, if detail.is_empty() { String::new() } else { format!(" -- {}", detail) });
        self.it(item).checks.push(Check { label: label.to_string(), ok: cond, detail });
        cond
    }
    fn eq<A: std::fmt::Debug + PartialEq>(&mut self, item: &str, label: &str, got: A, want: A) -> bool {
        let d = format!("got {:?}, expected {:?}", got, want);
        self.ok(item, label, got == want, d)
    }
    fn ev(&mut self, item: &str, s: impl Into<String>) {
        self.it(item).evidence.push(s.into());
    }
    fn note(&mut self, item: &str, s: impl Into<String>) {
        let s = s.into();
        println!("  [{}] note: {}", item, s);
        self.it(item).notes.push(s);
    }
    /// Expect Ok and return the value (records a check under `item`).
    fn accepted(&mut self, item: &str, label: &str, res: Result<String, String>) -> Option<String> {
        match res {
            Ok(v) => {
                self.ok(item, label, true, format!("{:?}", v));
                Some(v)
            }
            Err(e) => {
                self.ok(item, label, false, format!("refused: {:?}", e));
                None
            }
        }
    }
}

// ---------------------------------------------------------------- database helpers
// Each helper holds the app's shared connection only for one statement.

type P<'a> = &'a [&'a dyn rusqlite::ToSql];

fn cell(v: rusqlite::types::ValueRef) -> String {
    match v {
        rusqlite::types::ValueRef::Null => "NULL".to_string(),
        rusqlite::types::ValueRef::Integer(i) => i.to_string(),
        rusqlite::types::ValueRef::Real(f) => f.to_string(),
        rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).to_string(),
        rusqlite::types::ValueRef::Blob(b) => format!("<blob {}>", b.len()),
    }
}
/// Rows as strings; Err (not an empty list) if the SQL fails, so a typo cannot pass silently.
fn rows_strict(sql: &str, p: P) -> Result<Vec<Vec<String>>, String> {
    let c = get_connection()?;
    let mut st = c.prepare(sql).map_err(|e| e.to_string())?;
    let n = st.column_count();
    let it = st
        .query_map(p, |r| Ok((0..n).map(|i| r.get_ref(i).map(cell).unwrap_or_else(|_| "?".into())).collect::<Vec<_>>()))
        .map_err(|e| e.to_string())?;
    it.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}
fn rows(sql: &str, p: P) -> Vec<Vec<String>> {
    rows_strict(sql, p).unwrap_or_default()
}
fn one(sql: &str, p: P) -> Option<String> {
    rows(sql, p).into_iter().next().and_then(|r| r.into_iter().next()).filter(|v| v != "NULL")
}
fn int(sql: &str, p: P) -> Option<i64> {
    one(sql, p).and_then(|v| v.parse().ok())
}
fn ex(sql: &str, p: P) -> Result<usize, String> {
    let c = get_connection()?;
    c.execute(sql, p).map_err(|e| e.to_string())
}
fn batch(sql: &str) -> Result<(), String> {
    let c = get_connection()?;
    c.execute_batch(sql).map_err(|e| e.to_string())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn uid(name: &str) -> i64 {
    int("SELECT id FROM app_users WHERE name = ?1", &[&name]).unwrap_or_else(|| panic!("user {} not found", name))
}
fn today(modifier: &str) -> String {
    one(&format!("SELECT date('now','localtime'{})", modifier), &[]).unwrap()
}

// ---------------------------------------------------------------- outbox rows

#[derive(Debug, Clone)]
struct Ob {
    id: i64,
    key: String,
    event: String,
    record_type: String,
    record_id: String,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    would_have_gone_to: String,
    subject: String,
    body: String,
    status: String,
    mode: String,
    attempts: i64,
    next_attempt_at: String,
    last_error: String,
}

fn list(json: &str) -> Vec<String> {
    let mut v: Vec<String> = serde_json::from_str(json).unwrap_or_else(|_| vec![format!("<bad json {}>", json)]);
    v.sort();
    v
}
fn obs(where_sql: &str, p: P) -> Vec<Ob> {
    rows(
        &format!(
            "SELECT id, dedupe_key, event, COALESCE(record_type,''), COALESCE(record_id,''), to_addresses, cc_addresses, bcc_addresses,
                    COALESCE(would_have_gone_to,''), subject, body, status, mail_mode, attempts, COALESCE(next_attempt_at,''), COALESCE(last_error,'')
             FROM email_outbox WHERE {} ORDER BY id",
            where_sql
        ),
        p,
    )
    .into_iter()
    .map(|r| Ob {
        id: r[0].parse().unwrap(),
        key: r[1].clone(),
        event: r[2].clone(),
        record_type: r[3].clone(),
        record_id: r[4].clone(),
        to: list(&r[5]),
        cc: list(&r[6]),
        bcc: list(&r[7]),
        would_have_gone_to: r[8].clone(),
        subject: r[9].clone(),
        body: r[10].clone(),
        status: r[11].clone(),
        mode: r[12].clone(),
        attempts: r[13].parse().unwrap_or(-1),
        next_attempt_at: r[14].clone(),
        last_error: r[15].clone(),
    })
    .collect()
}
fn max_ob() -> i64 {
    int("SELECT COALESCE(MAX(id), 0) FROM email_outbox", &[]).unwrap_or(0)
}
fn ob_count() -> i64 {
    int("SELECT COUNT(*) FROM email_outbox", &[]).unwrap_or(-1)
}
fn sorted(v: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = v.iter().map(|s| s.to_lowercase()).collect();
    v.sort();
    v
}
fn short(o: &Ob) -> String {
    format!(
        "#{} {} [{}] key={} to={:?} cc={:?} subject={:?}",
        o.id, o.event, o.status, o.key, o.to, o.cc, o.subject
    )
}

/// The full set of checks on one workflow email in Dry run.
fn check_mail(r: &mut Run, item: &str, what: &str, o: &Ob, to: &[&str], cc: &[&str], subject: &str, words: &[&str]) {
    r.ok(item, &format!("{}: status Dry run, Mail mode Dry run, 0 attempts", what), o.status == "Dry run" && o.mode == "Dry run" && o.attempts == 0,
        format!("status {}, mode {}, attempts {}", o.status, o.mode, o.attempts));
    r.eq(item, &format!("{}: To", what), o.to.clone(), sorted(to));
    r.eq(item, &format!("{}: Cc", what), o.cc.clone(), sorted(cc));
    r.ok(item, &format!("{}: no Bcc", what), o.bcc.is_empty(), format!("{:?}", o.bcc));
    let want_subject = format!("{} {}", mail::TEST_TAG, subject);
    r.eq(item, &format!("{}: subject", what), o.subject.clone(), want_subject);
    r.ok(item, &format!("{}: body starts with the TEST MESSAGE line", what), o.body.starts_with(mail::TEST_LINE), o.body.lines().next().unwrap_or("").to_string());
    let missing: Vec<&&str> = words.iter().filter(|w| !o.body.contains(**w)).collect();
    r.ok(item, &format!("{}: body says {:?}", what, words), missing.is_empty(), if missing.is_empty() { String::new() } else { format!("missing {:?} in body {:?}", missing, o.body) });
    r.ok(item, &format!("{}: Administrator not a recipient", what), !o.to.iter().chain(o.cc.iter()).any(|a| a == ADMIN_EMAIL), "");
    r.ev(item, short(o));
}

/// Exactly one new row of `event`, and no other new rows except `also`.
fn only_new(r: &mut Run, item: &str, what: &str, new: &[Ob], event: &str, also: &[&str]) -> Option<Ob> {
    let mine: Vec<&Ob> = new.iter().filter(|o| o.event == event).collect();
    let others: Vec<&Ob> = new.iter().filter(|o| o.event != event && !also.contains(&o.event.as_str())).collect();
    r.eq(item, &format!("{}: exactly one new '{}' row", what, event), mine.len(), 1);
    r.ok(item, &format!("{}: no unexpected other rows", what), others.is_empty(), format!("{:?}", others.iter().map(|o| short(o)).collect::<Vec<_>>()));
    mine.first().map(|o| (*o).clone())
}

// ---------------------------------------------------------------- 33.11: the email may fail, the action may not

/// Workflow data (no timestamps) so two runs of the same action can be compared.
const SNAPSHOT: [&str; 12] = [
    "SELECT id, status, COALESCE(submitted_by,''), COALESCE(approved_by,'') FROM mri_reports ORDER BY id",
    "SELECT id, decision, original_severity, COALESCE(new_severity,''), COALESCE(assigned_to_user_id,''), COALESCE(acknowledgment_assigned_to_user_id,'') FROM mri_fault_approvals ORDER BY id",
    "SELECT id, tag_status, parts_status, COALESCE(assigned_technician,''), COALESCE(assigned_technician_user_id,''), COALESCE(verified_by,''), COALESCE(action_taken,''), COALESCE(repair_date,'') FROM mri_fault_rectifications ORDER BY id",
    "SELECT id, COALESCE(tag_status,'') FROM assets ORDER BY id",
    "SELECT id, status, moc_reference, COALESCE(revoked_by,''), COALESCE(revoke_reason,'') FROM asset_moc_exemptions ORDER BY id",
    "SELECT id, fault_approval_id, sent_by_user_id, sent_by_name FROM mri_fault_reminders ORDER BY id",
    "SELECT id, report_id, part, item_label, field, old_value, new_value, COALESCE(changed_by,'') FROM mri_report_edit_log ORDER BY id",
    "SELECT report_id, template_footer_field_id, value FROM mri_report_footer_values ORDER BY report_id, template_footer_field_id",
    "SELECT id, approval, status, COALESCE(superseded_by,'') FROM mri_templates ORDER BY id",
    "SELECT id, template_id, action, COALESCE(by_name,''), COALESCE(note,'') FROM mri_template_approval_log ORDER BY id",
    "SELECT report_id, template_checklist_item_id, COALESCE(status,''), COALESCE(severity,''), closure_status FROM mri_report_checklist_results ORDER BY report_id, template_checklist_item_id",
    "SELECT id, fault_approval_id, action, from_severity, COALESCE(to_severity,''), reviewer FROM mri_fault_decision_log ORDER BY id",
];
fn snapshot() -> String {
    SNAPSHOT
        .iter()
        .map(|q| match rows_strict(q, &[]) {
            Ok(v) => format!("{:?}", v),
            Err(e) => format!("ERROR {}: {}", q, e),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn warn_lines() -> usize {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir("logs") {
        for f in rd.flatten() {
            if let Ok(s) = std::fs::read_to_string(f.path()) {
                n += s.lines().filter(|l| l.contains("WARN EMAIL queue failed")).count();
            }
        }
    }
    n
}

fn outbox_table_ok() -> bool {
    int("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='email_outbox'", &[]) == Some(1)
        && int("SELECT COUNT(*) FROM sqlite_temp_master WHERE name='e2e_lock_outbox'", &[]) == Some(0)
}

/// Runs the action three times from the same starting point:
///   1. email_outbox missing (renamed) -- inside a savepoint that is rolled back,
///   2. email_outbox "locked" (every insert refused) -- inside a savepoint that is rolled back,
///   3. for real.
/// 33.11: all three must return the same result and leave the same workflow data.
/// Returns the real result and the outbox rows it added.
fn run3(r: &mut Run, label: &str, f: &dyn Fn() -> Result<String, String>) -> (Result<String, String>, Vec<Ob>) {
    let w0 = warn_lines();
    batch("SAVEPOINT e2e_missing; ALTER TABLE email_outbox RENAME TO email_outbox_hidden_e2e;").expect("hide outbox");
    let res_missing = f();
    let snap_missing = snapshot();
    batch("ROLLBACK TO e2e_missing; RELEASE e2e_missing;").expect("rollback missing");

    batch(
        "SAVEPOINT e2e_locked;
         CREATE TEMP TRIGGER e2e_lock_outbox BEFORE INSERT ON main.email_outbox
         BEGIN SELECT RAISE(ABORT, 'database table is locked (e2e test)'); END;",
    )
    .expect("lock outbox");
    let res_locked = f();
    let snap_locked = snapshot();
    batch("ROLLBACK TO e2e_locked; RELEASE e2e_locked;").expect("rollback locked");
    let _ = batch("DROP TRIGGER IF EXISTS temp.e2e_lock_outbox;");
    let w1 = warn_lines();

    let restored = outbox_table_ok();
    let before = max_ob();
    let res = f();
    let snap = snapshot();
    let new = obs("id > ?1", &[&before]);

    r.ok("33.11", &format!("{}: outbox table back after the probes", label), restored, "");
    r.ok("33.11", &format!("{}: succeeds for real", label), res.is_ok(), format!("{:?}", res));
    r.ok("33.11", &format!("{}: same result with email_outbox missing", label), res_missing == res, format!("missing {:?} / real {:?}", res_missing, res));
    r.ok("33.11", &format!("{}: same result with email_outbox locked", label), res_locked == res, format!("locked {:?} / real {:?}", res_locked, res));
    r.ok("33.11", &format!("{}: same data saved with email_outbox missing", label), snap_missing == snap, if snap_missing == snap { String::new() } else { diff(&snap_missing, &snap) });
    r.ok("33.11", &format!("{}: same data saved with email_outbox locked", label), snap_locked == snap, if snap_locked == snap { String::new() } else { diff(&snap_locked, &snap) });
    r.ev("33.11", format!("{}: result {:?}; email problems logged during the probes: {}; rows queued by the real run: {}", label, res, w1 - w0, new.len()));
    (res, new)
}
fn diff(a: &str, b: &str) -> String {
    a.lines()
        .zip(b.lines())
        .filter(|(x, y)| x != y)
        .map(|(x, y)| format!("probe {} | real {}", &x[..x.len().min(300)], &y[..y.len().min(300)]))
        .collect::<Vec<_>>()
        .join(" || ")
}

// ---------------------------------------------------------------- report helpers (what the wizard saves)

fn hf(tpl: i64, label: &str) -> Option<i64> {
    int(
        "SELECT thf.id FROM template_header_fields thf JOIN header_field_catalog c ON c.id = thf.header_field_id
         WHERE thf.template_id = ?1 AND LOWER(TRIM(c.label)) = LOWER(TRIM(?2))",
        &[&tpl, &label],
    )
}
fn ff(tpl: i64, label: &str) -> i64 {
    int(
        "SELECT tf.id FROM template_footer_fields tf JOIN footer_field_catalog c ON c.id = tf.footer_field_id
         WHERE tf.template_id = ?1 AND c.label = ?2",
        &[&tpl, &label],
    )
    .unwrap_or_else(|| panic!("footer field '{}' not on template {}", label, tpl))
}
fn item(tpl: i64, name: &str) -> (i64, String) {
    let r = rows(
        "SELECT tci.id, COALESCE(tci.severity, '') FROM template_checklist_items tci
         JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
         WHERE tci.template_id = ?1 AND LOWER(TRIM(cd.description)) = LOWER(TRIM(?2))",
        &[&tpl, &name],
    );
    let r = r.first().unwrap_or_else(|| panic!("checklist item '{}' not on template {}", name, tpl));
    (r[0].parse().unwrap(), r[1].clone())
}
fn set_h(rid: i64, tpl: i64, label: &str, value: &str, by: &str) {
    if let Some(f) = hf(tpl, label) {
        let _ = set_mri_report_header_value(rid, f, value.to_string(), Some(by.to_string()));
    }
}
fn cl(rid: i64, tci: i64, status: &str, sev: &str, issue: Option<&str>, action: Option<&str>, date: &str, by: &str) -> Result<String, String> {
    set_mri_report_checklist_result(MriReportChecklistResult {
        id: 0,
        report_id: rid,
        template_checklist_item_id: tci,
        status: Some(status.to_string()),
        severity: if sev.is_empty() { None } else { Some(sev.to_string()) },
        issue_details: issue.map(|s| s.to_string()),
        action_taken: action.map(|s| s.to_string()),
        date_observed: Some(date.to_string()),
        closure_status: "Pending".to_string(),
        reported_by: Some(by.to_string()),
        reported_at: None,
        repaired_on_site: false,
    })
}
fn approval_id(rid: i64, tci: i64) -> i64 {
    int("SELECT id FROM mri_fault_approvals WHERE report_id = ?1 AND template_checklist_item_id = ?2", &[&rid, &tci]).expect("approval row")
}
fn rect_id(aid: i64) -> i64 {
    int("SELECT id FROM mri_fault_rectifications WHERE fault_approval_id = ?1", &[&aid]).expect("rectification row")
}
fn tag(asset: i64) -> String {
    one("SELECT tag_status FROM assets WHERE id = ?1", &[&asset]).unwrap_or_default()
}
fn decide(id: i64, decision: &str, reviewer: &str, ack: Option<i64>, rectifier: Option<i64>) -> Result<String, String> {
    set_mri_fault_approval_decision(
        id,
        decision.to_string(),
        None,
        reviewer.to_string(),
        "In-Person".to_string(),
        Some("e2e email test decision".to_string()),
        reviewer.to_string(),
        false,
        None,
        ack,
        rectifier,
    )
}
fn rect_update(id: i64, tech: &str, tech_id: i64, parts: &str, date: Option<&str>, by: &str) -> Result<String, String> {
    update_mri_fault_rectification(MriFaultRectificationUpdate {
        id,
        assigned_technician: Some(tech.to_string()),
        parts_status: parts.to_string(),
        repair_date: date.map(|s| s.to_string()),
        updated_by: Some(by.to_string()),
        awaited_part: None,
        assigned_technician_user_id: Some(tech_id),
    })
}

// ---------------------------------------------------------------- shared state of the walk

struct W {
    admin: i64,
    sug: i64,
    abd: i64,
    dis: i64,
    kam: i64,
    rsdm: i64,
    asset1: i64,
    ctu: i64,
    pump: i64,
    rid: i64,
    bv_tci: i64,
    ag_tci: i64,
    bv: i64,
    ag: i64,
    bv_rect: i64,
    moc: i64,
    moc_ref: String,
    rem1: i64,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap()
}
fn real_db() -> PathBuf {
    repo_root().join("src/desktop/src-tauri/assets.db")
}
fn sha256_file(p: &std::path::Path) -> String {
    // Windows' own certutil, so no new library is needed.
    let out = std::process::Command::new("certutil").args(["-hashfile", &p.display().to_string(), "SHA256"]).output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).lines().nth(1).unwrap_or("").replace(' ', "").to_uppercase(),
        Err(e) => format!("certutil failed: {}", e),
    }
}
fn real_db_state() -> (u64, String, String) {
    let m = std::fs::metadata(real_db()).unwrap();
    (m.len(), format!("{:?}", m.modified().unwrap()), sha256_file(&real_db()))
}

// ================================================================ setup

fn setup_users(r: &mut Run) {
    for (name, email, role, country) in [JS_PK, JS_UAE, FSM_PK, FSM_UAE, FSM_OFF, RSDM] {
        let res = create_app_user(NewAppUser { name: name.into(), email: email.into(), role: role.into() });
        let ok = r.ok("setup", &format!("test user {} ({}) created", name, role), res.is_ok(), format!("{:?}", res));
        if !ok {
            continue;
        }
        let id = uid(name);
        if let Some(c) = country {
            let res = set_user_country_access(id, vec![c.to_string()]);
            r.ok("setup", &format!("{} limited to {}", name, c), res.is_ok(), format!("{:?}", res));
        }
    }
    let off = uid(FSM_OFF.0);
    let res = update_app_user(off, FSM_OFF.0.into(), FSM_OFF.1.into(), FSM_OFF.2.into(), false);
    r.ok("setup", "Test FSM Inactive switched off", res.is_ok(), format!("{:?}", res));
    let users = rows(
        "SELECT u.name, u.role, u.email, COALESCE(u.active,1), COALESCE((SELECT group_concat(country) FROM user_country_access c WHERE c.user_id = u.id),'all') FROM app_users u ORDER BY u.id",
        &[],
    );
    for u in users {
        r.ev("setup", format!("{} | {} | {} | active {} | countries {}", u[0], u[1], u[2], u[3], u[4]));
    }
}

// ================================================================ 33.1 / 40: submit

fn c33_1_submitted(r: &mut Run, w: &mut W) {
    let rid = create_mri_report(NewMriReport { template_id: w.ctu, asset_id: w.asset1, component_id: None }).expect("Draft report on ASSET1");
    w.rid = rid;
    let t = today("");
    let (country, sl, code) = {
        let a = rows("SELECT country, service_line, asset_code FROM assets WHERE id = ?1", &[&w.asset1]);
        (a[0][0].clone(), a[0][1].clone(), a[0][2].clone())
    };
    for (l, v) in [("Country", country.as_str()), ("Service Line", sl.as_str()), ("Asset No", code.as_str()), ("MR Initization Date", t.as_str()),
                   ("Maintenance Type", "Preventive"), ("Client", "Test Client"), ("Location", "Test Well TW-E2E"), ("Compliance Stage", "PRE-JOB"),
                   ("Pre-Mobilization Checklist ID", "PMC-2026-E2E1"), ("Current Engine Hours", "0")] {
        set_h(rid, w.ctu, l, v, SUG);
    }
    // Every item Pass with its default severity, then two Fails.
    for it in rows("SELECT id, COALESCE(severity,'') FROM template_checklist_items WHERE template_id = ?1 AND adhoc_report_id IS NULL", &[&w.ctu]) {
        let _ = cl(rid, it[0].parse().unwrap(), "Pass", &it[1], None, None, &t, SUG);
    }
    let (bv, bsev) = item(w.ctu, "Ball Valves");
    let (ag, asev) = item(w.ctu, "Agitator");
    w.bv_tci = bv;
    w.ag_tci = ag;
    r.eq("40", "template defaults Ball Valves Critical / Agitator Moderate", (bsev.as_str(), asev.as_str()), ("Critical", "Moderate"));
    let _ = cl(rid, bv, "Fail", "Critical", Some("Ball valve seat leaking (e2e)."), Some("Valve isolated, seat replacement requested."), &t, SUG);
    let _ = cl(rid, ag, "Fail", "Moderate", Some("Agitator shaft seal weeping (e2e)."), Some("Seal wiped, replacement requested."), &t, SUG);
    for (l, v) in [("Operator", SUG.to_string()), ("Operator Date", t.clone()), ("Supervisor", ABD.to_string()), ("Supervisor Date", t.clone())] {
        let _ = set_mri_report_footer_value(rid, ff(w.ctu, l), v, Some(SUG.to_string()));
    }
    r.eq("40", "outbox still empty before the first submit (Draft saves send nothing)", ob_count(), 0);

    let (res, new) = run3(r, "submit_mri_report", &|| submit_mri_report(rid, SUG.into()));
    r.eq("40", "submit: same message as before", res.clone(), Ok("Report submitted".to_string()));
    r.eq("40", "submit: status Submitted", one("SELECT status FROM mri_reports WHERE id = ?1", &[&rid]), Some("Submitted".into()));
    r.eq("40", "submit: ASSET1 Red (Critical fault)", tag(w.asset1), "Red".to_string());
    if let Some(o) = only_new(r, "41", "8.1 submit", &new, "report-submitted", &[]) {
        check_mail(r, "33.1", "8.1 submitted", &o,
            &[ABD_EMAIL, JS_PK.1], &[],
            &format!("MR-I report #{} submitted - please endorse (ASSET1)", rid),
            &[&format!("MR-I report #{} - unit ASSET1 - PAKISTAN", rid), &format!("Submitted by {}", SUG), "waiting for your endorsement"]);
        r.ok("33.1", "8.1: Job Supervisor limited to UAE not included", !o.to.contains(&JS_UAE.1.to_string()), format!("{:?}", o.to));
        check_mail(r, "41", "8.1", &o, &[ABD_EMAIL, JS_PK.1], &[], &format!("MR-I report #{} submitted - please endorse (ASSET1)", rid), &[]);
    }
}

// ================================================================ 33.8: edits after submission

fn c33_8_report_edited(r: &mut Run, w: &mut W) {
    let rid = w.rid;
    let y = today(",'-1 day'");
    let sup = ff(w.ctu, "Supervisor");
    let sup_d = ff(w.ctu, "Supervisor Date");
    let op_d = ff(w.ctu, "Operator Date");
    let op = ff(w.ctu, "Operator");

    // First edit by the Job Supervisor (not the submitter): one email.
    let (res, new) = run3(r, "set_mri_report_footer_value (Abdulla, 1st edit)", &|| set_mri_report_footer_value(rid, sup, format!("{} (checked)", ABD), Some(ABD.into())));
    r.eq("33.8", "edit 1: same message as before", res, Ok("Footer value saved".to_string()));
    let first = only_new(r, "41", "8.8 first edit by Abdulla", &new, "report-edited", &[]);
    if let Some(o) = &first {
        check_mail(r, "33.8", "8.8 edited by Abdulla", o, &[SUG_EMAIL], &[],
            &format!("Your MR-I report #{} was changed after submission", rid),
            &[&format!("{} changed your report after you submitted it", ABD), &format!("MR-I report #{}", rid)]);
        check_mail(r, "41", "8.8", o, &[SUG_EMAIL], &[], &format!("Your MR-I report #{} was changed after submission", rid), &[]);
    }
    // Two more field edits by the same editor the same day: no further email (42 "saved twice").
    let before = max_ob();
    let e2 = set_mri_report_footer_value(rid, sup_d, y.clone(), Some(ABD.into()));
    let e3 = set_mri_report_footer_value(rid, op_d, y.clone(), Some(ABD.into()));
    let logged = int("SELECT COUNT(*) FROM mri_report_edit_log WHERE report_id = ?1 AND changed_by = ?2", &[&rid, &ABD]).unwrap_or(0);
    r.ok("33.8", "edits 2 and 3 by Abdulla saved", e2.is_ok() && e3.is_ok(), format!("{:?} {:?}", e2, e3));
    r.eq("33.8", "three changes by Abdulla in the change log", logged, 3);
    r.eq("33.8", "still ONE report-edited row for Abdulla after three edits", obs("event = 'report-edited' AND dedupe_key LIKE ?1", &[&format!("%-{}", ABD.to_lowercase().replace(' ', "-"))]).len(), 1);
    r.eq("42", "8.8: Abdulla's 2nd and 3rd edits the same day add no row", obs("id > ?1", &[&before]).len(), 0);

    // The operator edits her own report: logged, but no email.
    let before = max_ob();
    let own = set_mri_report_footer_value(rid, op, format!("{}.", SUG), Some(SUG.into()));
    let own_logged = int("SELECT COUNT(*) FROM mri_report_edit_log WHERE report_id = ?1 AND changed_by = ?2", &[&rid, &SUG]).unwrap_or(0);
    r.ok("33.8", "operator's own edit saved and logged", own.is_ok() && own_logged == 1, format!("{:?}, logged {}", own, own_logged));
    r.eq("33.8", "NO row when the operator edits her own report", obs("id > ?1", &[&before]).len(), 0);

    // A second editor the same day: a separate email (one per editor per report per day).
    let before = max_ob();
    let d2 = set_mri_report_footer_value(rid, sup, format!("{} (checked by DIS)", ABD), Some(DIS.into()));
    let new = obs("id > ?1", &[&before]);
    r.ok("33.8", "edit by Disantha saved", d2.is_ok(), format!("{:?}", d2));
    if let Some(o) = only_new(r, "33.8", "8.8 edit by a second editor", &new, "report-edited", &[]) {
        check_mail(r, "33.8", "8.8 edited by Disantha", &o, &[SUG_EMAIL], &[],
            &format!("Your MR-I report #{} was changed after submission", rid), &[&format!("{} changed your report", DIS)]);
    }
    r.eq("33.8", "report-edited rows on this report: one per editor (2)", obs("event = 'report-edited' AND record_id = ?1", &[&rid.to_string()]).len(), 2);

    // Same notify called again directly: still one row (42).
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_report_edited(&c, rid, ABD);
        mail::notify_report_edited(&c, rid, &format!("  {}  ", ABD.to_uppercase()));
    }
    r.eq("42", "8.8: notify_report_edited called again (also in other case / spaces) adds no row", obs("id > ?1", &[&before]).len(), 0);
}

// ================================================================ 33.2: endorse / escalate

fn c33_2_escalated(r: &mut Run, w: &mut W) {
    let rid = w.rid;
    let kam = w.kam;
    let (res, new) = run3(r, "endorse_mri_report", &|| endorse_mri_report(rid, ABD.into(), kam));
    r.ok("40", "endorse: same message as before (2 faults escalated)", res.as_ref().map_or(false, |m| m.starts_with("Report endorsed") && m.contains("2 fault(s) escalated for review")), format!("{:?}", res));
    r.eq("40", "endorse: status Escalated", one("SELECT status FROM mri_reports WHERE id = ?1", &[&rid]), Some("Escalated".into()));
    w.bv = approval_id(rid, w.bv_tci);
    w.ag = approval_id(rid, w.ag_tci);
    if let Some(o) = only_new(r, "41", "8.2 endorse", &new, "report-escalated", &[]) {
        check_mail(r, "33.2", "8.2 escalated", &o, &[KAM_EMAIL], &[],
            &format!("Fault review needed: MR-I report #{} (2 faults)", rid),
            &[&format!("Endorsed by {} and escalated to you", ABD), "2 Moderate/Critical faults need your decision"]);
        check_mail(r, "41", "8.2", &o, &[KAM_EMAIL], &[], &format!("Fault review needed: MR-I report #{} (2 faults)", rid), &[]);
    }
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_report_submitted(&c, rid, SUG);
        mail::notify_report_escalated(&c, rid, ABD, kam, 2);
    }
    r.eq("42", "8.1 / 8.2: notify_report_submitted and notify_report_escalated called again add no row", obs("id > ?1", &[&before]).len(), 0);
}

// ================================================================ 33.4: reminders

fn c33_4_fault_reminder(r: &mut Run, w: &mut W) {
    let (bv, rsdm, rid) = (w.bv, w.rsdm, w.rid);
    let (res, new) = run3(r, "send_fault_reminder (1st)", &|| send_fault_reminder(bv, rsdm));
    r.eq("33.4", "reminder 1: same message as before", res, Ok("Reminder sent".to_string()));
    w.rem1 = int("SELECT MAX(id) FROM mri_fault_reminders WHERE fault_approval_id = ?1", &[&bv]).unwrap_or(0);
    let subj = format!("Reminder: fault review waiting on MR-I report #{}", rid);
    if let Some(o) = only_new(r, "41", "8.4 reminder", &new, "fault-reminder", &[]) {
        check_mail(r, "33.4", "8.4 reminder 1", &o, &[KAM_EMAIL], &[RSDM.1], &subj,
            &["Fault: Ball Valves (Critical)", &format!("{} reminds you that this fault is still waiting", RSDM.0)]);
        check_mail(r, "41", "8.4", &o, &[KAM_EMAIL], &[RSDM.1], &subj, &[]);
    }
    // A second, separate reminder on the same fault is legitimate: a second row (42).
    let before = max_ob();
    let res2 = send_fault_reminder(bv, rsdm);
    let new2 = obs("id > ?1", &[&before]);
    r.eq("33.4", "reminder 2: same message", res2, Ok("Reminder sent".to_string()));
    r.eq("42", "8.4: a second reminder on the same fault adds a second row (legitimate)", new2.iter().filter(|o| o.event == "fault-reminder").count(), 1);
    if let Some(o) = new2.first() {
        check_mail(r, "33.4", "8.4 reminder 2", o, &[KAM_EMAIL], &[RSDM.1], &subj, &[]);
    }
    r.eq("42", "8.4: two reminder rows on this fault in total", obs("event = 'fault-reminder' AND record_id = ?1", &[&bv.to_string()]).len(), 2);
    // The same reminder notified again: no row.
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_fault_reminder(&c, w.rem1, RSDM.0);
    }
    r.eq("42", "8.4: notify_fault_reminder for the same reminder again adds no row", obs("id > ?1", &[&before]).len(), 0);
    // A non-manager cannot send one, and nothing is queued.
    let before = max_ob();
    let sug = w.sug;
    let refused = send_fault_reminder(bv, sug);
    r.ok("33.4", "operator cannot send a reminder (unchanged rule), nothing queued", refused.is_err() && obs("id > ?1", &[&before]).is_empty(), format!("{:?}", refused));
}

// ================================================================ 33.9: MOC exemption recorded

fn c33_9_moc_recorded(r: &mut Run, w: &mut W) {
    let asset1 = w.asset1;
    let (from, until) = (today(""), today(",'+7 day'"));
    w.moc_ref = "MOC-E2E-0001".to_string();
    let mref = w.moc_ref.clone();
    let mk = move || MocExemptionInput {
        asset_id: asset1,
        moc_reference: mref.clone(),
        approved_by: "Test Country Manager".into(),
        limitations: "Low-pressure work only (e2e).".into(),
        required_controls: "Daily valve check (e2e).".into(),
        valid_from: from.clone(),
        valid_until: until.clone(),
        return_conditions: "Seat replaced and function tested (e2e).".into(),
    };
    r.eq("33.9", "ASSET1 is Red before the exemption", tag(asset1), "Red".to_string());
    let (res, new) = run3(r, "create_moc_exemption", &|| create_moc_exemption(mk(), KAM.into()));
    r.eq("33.9", "recorded: same message as before", res, Ok("Exemption recorded".to_string()));
    w.moc = int("SELECT MAX(id) FROM asset_moc_exemptions WHERE asset_id = ?1", &[&asset1]).unwrap_or(0);
    let subj = format!("MOC exemption {} for ASSET1: recorded", w.moc_ref);
    let to = [KAM_EMAIL, FSM_PK.1];
    if let Some(o) = only_new(r, "41", "8.9 recorded", &new, "moc-exemption", &[]) {
        check_mail(r, "33.9", "8.9 recorded", &o, &to, &[], &subj, &[&format!("MOC exemption {} was recorded by {}", w.moc_ref, KAM), "Unit ASSET1 (PAKISTAN)"]);
        r.ok("33.9", "8.9: FSM limited to UAE, inactive FSM and other roles not included", !o.to.iter().any(|a| a == FSM_UAE.1 || a == FSM_OFF.1 || a == ABD_EMAIL || a == SUG_EMAIL), format!("{:?}", o.to));
        check_mail(r, "41", "8.9 recorded", &o, &to, &[], &subj, &[]);
    }
}

// ================================================================ 33.3 / 33.5: decisions and repair assignment

fn c33_3_fault_decision(r: &mut Run, w: &mut W) {
    let rid = w.rid;
    let (ag, abd) = (w.ag, w.abd);
    // Moderate fault approved, Abdulla asked to acknowledge -> Cc Abdulla.
    let (res, new) = run3(r, "set_mri_fault_approval_decision (Agitator, Moderate, ack Abdulla)", &|| decide(ag, "Approved", KAM, Some(abd), None));
    r.eq("40", "decide Agitator: same message as before", res, Ok("Fault approval decision saved".to_string()));
    let subj = format!("Fault decision on MR-I report #{}: Approved", rid);
    if let Some(o) = only_new(r, "41", "8.3 decision (Moderate)", &new, "fault-decision", &[]) {
        check_mail(r, "33.3", "8.3 Agitator approved", &o, &[SUG_EMAIL], &[ABD_EMAIL], &subj,
            &["Fault: Agitator", "Decision: approved (Moderate)", &format!("by {}", KAM), "You are copied because you are asked to acknowledge"]);
        check_mail(r, "41", "8.3", &o, &[SUG_EMAIL], &[ABD_EMAIL], &subj, &[]);
    }
    // Critical fault approved with Disantha named as the rectifier -> 8.3 (no Cc) and 8.5 to Disantha.
    let (bv, dis) = (w.bv, w.dis);
    let (res, new) = run3(r, "set_mri_fault_approval_decision (Ball Valves, Critical, rectifier Disantha)", &|| decide(bv, "Approved", KAM, None, Some(dis)));
    r.eq("40", "decide Ball Valves: same message as before", res, Ok("Fault approval decision saved".to_string()));
    w.bv_rect = rect_id(bv);
    r.eq("40", "Ball Valves repair assigned to Disantha (FB-013)", one("SELECT assigned_technician_user_id FROM mri_fault_rectifications WHERE id = ?1", &[&w.bv_rect]), Some(dis.to_string()));
    if let Some(o) = only_new(r, "33.3", "8.3 decision (Critical)", &new, "fault-decision", &["repair-assigned"]) {
        check_mail(r, "33.3", "8.3 Ball Valves approved", &o, &[SUG_EMAIL], &[], &subj, &["Fault: Ball Valves", "Decision: approved (Critical)"]);
        r.ok("33.3", "8.3: no acknowledge line when nobody is copied", !o.body.contains("You are copied"), "");
    }
    let subj5 = format!("Repair assigned to you: MR-I report #{} (ASSET1)", rid);
    if let Some(o) = only_new(r, "41", "8.5 assigned at decision", &new, "repair-assigned", &["fault-decision"]) {
        check_mail(r, "33.5", "8.5 assigned to Disantha (at decision)", &o, &[DIS_EMAIL], &[], &subj5,
            &["Fault: Ball Valves (Critical)", &format!("Assigned to you by {}", KAM), "Rectification Queue"]);
        check_mail(r, "41", "8.5", &o, &[DIS_EMAIL], &[], &subj5, &[]);
    }
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_fault_decision(&c, ag, KAM);
        mail::notify_fault_decision(&c, bv, KAM);
        mail::notify_repair_assigned(&c, w.bv_rect, KAM);
    }
    r.eq("42", "8.3 / 8.5: notify_fault_decision and notify_repair_assigned called again add no row", obs("id > ?1", &[&before]).len(), 0);
}

fn c33_5_repair_assigned(r: &mut Run, w: &mut W) {
    let (id, abd, rid) = (w.bv_rect, w.abd, w.rid);
    // MMS stores times to the second and the 8.5 dedupe step is the assignment time, so wait
    // past the second of the first assignment, as any person using the screen would.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // The person changes (Disantha -> Abdulla): one email to Abdulla.
    let (res, new) = run3(r, "update_mri_fault_rectification (assign Abdulla)", &|| rect_update(id, ABD, abd, "Ordered", None, DIS));
    r.eq("40", "assign repair: same message as before", res, Ok("Rectification updated".to_string()));
    if let Some(o) = only_new(r, "33.5", "8.5 reassigned", &new, "repair-assigned", &[]) {
        check_mail(r, "33.5", "8.5 reassigned to Abdulla", &o, &[ABD_EMAIL], &[],
            &format!("Repair assigned to you: MR-I report #{} (ASSET1)", rid), &[&format!("Assigned to you by {}", DIS)]);
    }
    // Same person saved again (repair date and parts added): no email.
    let t = today("");
    let before = max_ob();
    let res = rect_update(id, ABD, abd, "Available", Some(&t), DIS);
    r.eq("33.5", "update with the same assignee: same message", res, Ok("Rectification updated".to_string()));
    r.eq("33.5", "NO email when the assignee did not change", obs("id > ?1", &[&before]).len(), 0);
    r.eq("42", "8.5: the same assignment saved again adds no row", obs("id > ?1", &[&before]).len(), 0);
    r.eq("33.5", "two repair-assigned rows for this repair (Disantha, then Abdulla)", obs("event = 'repair-assigned' AND record_id = ?1", &[&id.to_string()]).len(), 2);

    // Edge case: the assignee changed twice within the same second (on the Agitator follow-up).
    let ag_rect = rect_id(w.ag);
    let dis = w.dis;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let before = max_ob();
    let a = rect_update(ag_rect, DIS, dis, "Awaiting", None, KAM);
    let t1 = one("SELECT assigned_at FROM mri_fault_rectifications WHERE id = ?1", &[&ag_rect]).unwrap_or_default();
    let b = rect_update(ag_rect, ABD, abd, "Awaiting", None, KAM);
    let t2 = one("SELECT assigned_at FROM mri_fault_rectifications WHERE id = ?1", &[&ag_rect]).unwrap_or_default();
    let new = obs("id > ?1", &[&before]);
    let to: Vec<Vec<String>> = new.iter().map(|o| o.to.clone()).collect();
    if t1 == t2 {
        r.ok("33.5", "edge case: reassigned Disantha -> Abdulla within the same second, both are emailed", new.len() == 2,
            format!("assigned_at {} then {}: {} row(s) {:?}. The 8.5 dedupe step must include the assignee (fixed 4 Dec 2026: assigned_at + assignee user id), otherwise the second person's email is dropped as a duplicate.", t1, t2, new.len(), to));
    } else {
        r.note("33.5", format!("edge case not reproduced: the two assignments fell in different seconds ({} / {}); {} row(s).", t1, t2, new.len()));
    }
    r.ok("33.5", "edge case: both updates saved", a.is_ok() && b.is_ok(), format!("{:?} / {:?}", a, b));
    r.ev("33.5", format!("same-second reassignment on rectification #{}: assigned_at {} / {}; rows {:?}", ag_rect, t1, t2, new.iter().map(short).collect::<Vec<_>>()));
}

// ================================================================ 33.6: verify

fn c33_6_repair_verified(r: &mut Run, w: &mut W) {
    let (id, rid) = (w.bv_rect, w.rid);
    // A second exemption, left Active, to see what happens to it when the unit goes Green.
    let moc2 = create_moc_exemption(MocExemptionInput {
        asset_id: w.asset1,
        moc_reference: "MOC-E2E-0002".into(),
        approved_by: "Test Country Manager".into(),
        limitations: "Low-pressure work only (e2e).".into(),
        required_controls: "Daily valve check (e2e).".into(),
        valid_from: today(""),
        valid_until: today(",'+7 day'"),
        return_conditions: "Seat replaced and function tested (e2e).".into(),
    }, KAM.into());
    let moc2_id = int("SELECT MAX(id) FROM asset_moc_exemptions WHERE asset_id = ?1", &[&w.asset1]).unwrap_or(0);
    r.ok("33.9", "second exemption MOC-E2E-0002 recorded (left Active)", moc2.is_ok(), format!("{:?}", moc2));
    let (res, new) = run3(r, "verify_mri_fault_rectification", &|| verify_mri_fault_rectification(id, DIS.into(), true, Some(ACTION_TAKEN.into())));
    r.eq("40", "verify: same message as before", res, Ok("Rectification verified -- tag removed".to_string()));
    let unit = tag(w.asset1);
    r.eq("40", "verify: ASSET1 back to Green (only a Planned Moderate follow-up remains)", unit.clone(), "Green".to_string());
    let tag_words = if unit == "Green" { "The unit is back to Green.".to_string() } else { format!("The unit is still {}", unit) };
    let subj = format!("Repair verified: MR-I report #{} (ASSET1)", rid);
    if let Some(o) = only_new(r, "41", "8.6 verify", &new, "repair-verified", &[]) {
        check_mail(r, "33.6", "8.6 verified", &o, &[SUG_EMAIL, ABD_EMAIL, JS_PK.1], &[], &subj,
            &["Fault: Ball Valves", &format!("Repair verified by {}", DIS), &format!("Action taken: {}", ACTION_TAKEN), &tag_words]);
        r.ok("33.6", "8.6: says whether the unit is back to Green, matching the unit's real tag", o.body.contains(&tag_words), format!("unit tag {}", unit));
        check_mail(r, "41", "8.6", &o, &[SUG_EMAIL, ABD_EMAIL, JS_PK.1], &[], &subj, &[]);
    }
    let st = one("SELECT status FROM asset_moc_exemptions WHERE id = ?1", &[&moc2_id]).unwrap_or_default();
    let moc_rows = new.iter().filter(|o| o.event == "moc-exemption").count();
    r.note("33.9", format!("Observation: when the unit went back to Green, MMS set the still-active exemption MOC-E2E-0002 to '{}' by itself and queued {} MOC email(s). 8.9 covers recorded / revoked only; decided 4 Dec 2026: no separate email for an automatic close (Manual 6.1.5).", st, moc_rows));
    r.eq("33.9", "no email when an exemption closes automatically (decision 4 Dec 2026)", moc_rows, 0);
    r.ev("33.9", format!("MOC-E2E-0002 after verify: status {}", st));
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_repair_verified(&c, id, DIS);
    }
    r.eq("42", "8.6: notify_repair_verified called again adds no row", obs("id > ?1", &[&before]).len(), 0);
}

// ================================================================ 33.9: MOC revoked

fn c33_9_moc_revoked(r: &mut Run, w: &mut W) {
    let id = w.moc;
    let (res, new) = run3(r, "revoke_moc_exemption", &|| revoke_moc_exemption(id, KAM.into(), "Exemption withdrawn by the FSM (e2e).".into()));
    r.eq("33.9", "revoked: same message as before", res, Ok("Exemption revoked".to_string()));
    let subj = format!("MOC exemption {} for ASSET1: revoked", w.moc_ref);
    if let Some(o) = only_new(r, "41", "8.9 revoked", &new, "moc-exemption", &[]) {
        check_mail(r, "33.9", "8.9 revoked", &o, &[KAM_EMAIL, FSM_PK.1], &[], &subj,
            &[&format!("MOC exemption {} was revoked by {}", w.moc_ref, KAM), "Reason: Exemption withdrawn by the FSM (e2e).", "can no longer be deployed under this exemption"]);
    }
    r.eq("33.9", "one 'recorded' and one 'revoked' row for this exemption", obs("event = 'moc-exemption' AND record_id = ?1", &[&id.to_string()]).len(), 2);
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_moc(&c, id, KAM);
    }
    r.eq("42", "8.9: notify_moc called again adds no row", obs("id > ?1", &[&before]).len(), 0);
}

// ================================================================ 33.7: close

fn c33_7_closed(r: &mut Run, w: &mut W) {
    let rid = w.rid;
    let (res, new) = run3(r, "close_mri_report", &|| close_mri_report(rid, ABD.into()));
    r.eq("40", "close: same message as before", res, Ok("Report closed".to_string()));
    r.eq("40", "close: status Approved", one("SELECT status FROM mri_reports WHERE id = ?1", &[&rid]), Some("Approved".into()));
    let subj = format!("MR-I report #{} closed", rid);
    if let Some(o) = only_new(r, "41", "8.7 close", &new, "report-closed", &[]) {
        check_mail(r, "33.7", "8.7 closed", &o, &[SUG_EMAIL], &[], &subj, &[&format!("Your report was closed by {}", ABD)]);
        check_mail(r, "41", "8.7", &o, &[SUG_EMAIL], &[], &subj, &[]);
    }
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_report_closed(&c, rid, ABD);
    }
    r.eq("42", "8.7: notify_report_closed called again adds no row", obs("id > ?1", &[&before]).len(), 0);
    let all = obs("record_type = 'mri_report' AND record_id = ?1 AND event IN ('report-submitted','report-escalated','report-closed')", &[&rid.to_string()]);
    r.ev("40", format!("walk submit -> endorse -> decide -> assign -> verify -> close on report #{}: {} report emails, all {:?}", rid, all.len(), all.iter().map(|o| o.status.clone()).collect::<Vec<_>>()));
}

// ================================================================ 33.10: template workflow

fn tpl_submit_endorse(r: &mut Run, item: &str, tpl: i64, w: &W) -> bool {
    let a = submit_mri_template(tpl, w.dis, Some("e2e test change".into()));
    let b = endorse_mri_template(tpl, w.kam, None);
    r.ok(item, &format!("template {} submitted and endorsed", tpl), a.is_ok() && b.is_ok(), format!("{:?} / {:?}", a, b))
}

fn c33_10_template_workflow(r: &mut Run, w: &mut W) {
    let endorsers = [KAM_EMAIL, FSM_PK.1, FSM_UAE.1, RSDM.1];
    let approvers = [RSDM.1];
    // Independent cross-check of the expected lists from role_permissions (no app code).
    let by_role = |code: &str| -> Vec<String> {
        let mut v: Vec<String> = rows(
            "SELECT LOWER(u.email) FROM app_users u JOIN role_permissions rp ON rp.role = u.role
             WHERE rp.permission_code = ?1 AND u.role <> 'Administrator' AND COALESCE(u.active,1) = 1 AND COALESCE(TRIM(u.email),'') <> ''",
            &[&code],
        )
        .into_iter()
        .map(|r| r[0].clone())
        .collect();
        v.sort();
        v
    };
    r.eq("33.10", "expected endorsers match role_permissions (mri_templates.endorse)", by_role("mri_templates.endorse"), sorted(&endorsers));
    r.eq("33.10", "expected approvers match role_permissions (mri_templates.approve)", by_role("mri_templates.approve"), sorted(&approvers));
    r.eq("33.10", "no user permission overrides in the test database", int("SELECT COUNT(*) FROM user_permission_overrides", &[]), Some(0));

    let rev = match create_mri_template_revision(w.pump, w.dis) {
        Ok(id) => id,
        Err(e) => {
            r.ok("33.10", "new version of PUMP UNIT started by Disantha", false, e);
            return;
        }
    };
    let name = one("SELECT template_name FROM mri_templates WHERE id = ?1", &[&rev]).unwrap_or_default();
    let (dis, kam, rsdm) = (w.dis, w.kam, w.rsdm);

    // Submitted -> endorse holders.
    let (res, new) = run3(r, "submit_mri_template", &|| submit_mri_template(rev, dis, Some("e2e test change".into())));
    r.eq("33.10", "submit: same message as before", res, Ok("Sent to the Maintenance Manager / FSM for review".to_string()));
    let s_sub = format!("MR-I template \"{}\" sent for your review", name);
    if let Some(o) = only_new(r, "41", "8.10 Submitted", &new, "template-step", &[]) {
        check_mail(r, "33.10", "8.10 Submitted", &o, &endorsers, &[], &s_sub, &[&format!("{} sent it for review", DIS), "Note: e2e test change"]);
        check_mail(r, "41", "8.10", &o, &endorsers, &[], &s_sub, &[]);
    }
    // Rejected -> the user who submitted it.
    let (res, new) = run3(r, "reject_mri_template", &|| reject_mri_template(rev, kam, "Add the e2e question (test).".into()));
    r.eq("33.10", "reject: same message as before", res, Ok("Sent back to the Maintenance Supervisor".to_string()));
    if let Some(o) = only_new(r, "33.10", "8.10 Rejected", &new, "template-step", &[]) {
        check_mail(r, "33.10", "8.10 Rejected", &o, &[DIS_EMAIL], &[], &format!("MR-I template \"{}\" sent back", name), &[&format!("{} sent it back for changes", KAM), "Note: Add the e2e question"]);
    }
    // Submitted again (a new step, so a new email), then Endorsed -> approve holders.
    let before = max_ob();
    let again = submit_mri_template(rev, dis, None);
    let new = obs("id > ?1", &[&before]);
    r.ok("33.10", "resubmitted after the send-back", again.is_ok(), format!("{:?}", again));
    if let Some(o) = only_new(r, "33.10", "8.10 Submitted again", &new, "template-step", &[]) {
        check_mail(r, "33.10", "8.10 Submitted again", &o, &endorsers, &[], &s_sub, &[]);
    }
    let (res, new) = run3(r, "endorse_mri_template", &|| endorse_mri_template(rev, kam, None));
    r.eq("33.10", "endorse: same message as before", res, Ok("Endorsed and sent to the Regional Maintenance Manager for approval".to_string()));
    if let Some(o) = only_new(r, "33.10", "8.10 Endorsed", &new, "template-step", &[]) {
        check_mail(r, "33.10", "8.10 Endorsed", &o, &approvers, &[], &format!("MR-I template \"{}\" endorsed - please approve", name), &[&format!("{} endorsed it", KAM)]);
    }
    // Approved -> the user who submitted it. (approve opens its own transaction, so it is not
    // run inside a savepoint; 33.11 for approve uses two separate versions below.)
    let before = max_ob();
    let res = approve_mri_template(rev, rsdm, None);
    let new = obs("id > ?1", &[&before]);
    r.eq("33.10", "approve: same message as before", res.clone(), Ok("Approved and in use".to_string()));
    r.eq("33.10", "approve: new version Approved and Active, old one replaced",
        (one("SELECT approval || '/' || status FROM mri_templates WHERE id = ?1", &[&rev]), one("SELECT status || '/' || COALESCE(superseded_by,'') FROM mri_templates WHERE id = ?1", &[&w.pump])),
        (Some("Approved/Active".into()), Some(format!("Inactive/{}", rev))));
    if let Some(o) = only_new(r, "33.10", "8.10 Approved", &new, "template-step", &[]) {
        check_mail(r, "33.10", "8.10 Approved", &o, &[DIS_EMAIL], &[], &format!("MR-I template \"{}\" approved and in use", name), &[&format!("{} approved it", RSDM.0)]);
    }
    let before = max_ob();
    {
        let c = get_connection().unwrap();
        mail::notify_template_step(&c, rev, RSDM.0);
    }
    r.eq("42", "8.10: notify_template_step for the same step again adds no row", obs("id > ?1", &[&before]).len(), 0);
    let tpl_rows = obs("event = 'template-step'", &[]);
    r.ok("33.10", "the Administrator is never a template recipient", !tpl_rows.iter().any(|o| o.to.iter().chain(o.cc.iter()).any(|a| a == ADMIN_EMAIL)), format!("{} template rows", tpl_rows.len()));

    // 33.11 for approve_mri_template: two more versions of COILED TUBING UNIT, one approved with
    // email_outbox missing, the next with it locked; each compared with the PUMP UNIT approval.
    for (variant, setup, teardown) in [
        ("missing", "ALTER TABLE email_outbox RENAME TO email_outbox_hidden_e2e;", "ALTER TABLE email_outbox_hidden_e2e RENAME TO email_outbox;"),
        ("locked", "CREATE TEMP TRIGGER e2e_lock_outbox BEFORE INSERT ON main.email_outbox BEGIN SELECT RAISE(ABORT, 'database table is locked (e2e test)'); END;", "DROP TRIGGER IF EXISTS temp.e2e_lock_outbox;"),
    ] {
        let base = one("SELECT id FROM mri_templates WHERE template_name = 'COILED TUBING UNIT' AND status = 'Active'", &[]).and_then(|v| v.parse::<i64>().ok());
        let Some(base) = base else { r.ok("33.11", "COILED TUBING UNIT in use", false, ""); continue };
        let v = match create_mri_template_revision(base, w.dis) {
            Ok(v) => v,
            Err(e) => { r.ok("33.11", &format!("approve_mri_template ({}): new CTU version", variant), false, e); continue; }
        };
        if !tpl_submit_endorse(r, "33.11", v, w) { continue; }
        let before = max_ob();
        let w0 = warn_lines();
        batch(setup).expect("probe setup");
        let res = approve_mri_template(v, rsdm, None);
        batch(teardown).expect("probe teardown");
        let state = (one("SELECT approval || '/' || status FROM mri_templates WHERE id = ?1", &[&v]), one("SELECT status || '/' || COALESCE(superseded_by,'') FROM mri_templates WHERE id = ?1", &[&base]));
        r.ok("33.11", &format!("approve_mri_template with email_outbox {}: outbox table back", variant), outbox_table_ok(), "");
        r.eq("33.11", &format!("approve_mri_template with email_outbox {}: same result", variant), res.clone(), Ok("Approved and in use".to_string()));
        r.eq("33.11", &format!("approve_mri_template with email_outbox {}: same data (Approved/Active, old version replaced)", variant), state, (Some("Approved/Active".into()), Some(format!("Inactive/{}", v))));
        r.eq("33.11", &format!("approve_mri_template with email_outbox {}: no row queued", variant), obs("id > ?1", &[&before]).len(), 0);
        r.ev("33.11", format!("approve_mri_template ({}) on CTU version {}: {:?}; email problems logged: {}", variant, v, res, warn_lines() - w0));
    }
}

// ================================================================ 41: the whole outbox after the walk

fn c41_dry_run_all_events(r: &mut Run) {
    let all = obs("1 = 1", &[]);
    let mut by_event: BTreeMap<String, usize> = BTreeMap::new();
    for o in &all {
        *by_event.entry(o.event.clone()).or_default() += 1;
    }
    r.ev("41", format!("outbox after the walk: {} rows by event {:?}", all.len(), by_event));
    let events = ["report-submitted", "report-escalated", "fault-decision", "fault-reminder", "repair-assigned", "repair-verified", "report-closed", "report-edited", "moc-exemption", "template-step"];
    for e in events {
        r.ok("41", &format!("event {} produced at least one row", e), by_event.get(e).copied().unwrap_or(0) > 0, format!("{}", by_event.get(e).copied().unwrap_or(0)));
    }
    let bad: Vec<String> = all.iter().filter(|o| o.status != "Dry run" || o.mode != "Dry run" || o.attempts != 0 || !o.next_attempt_at.is_empty()).map(short).collect();
    r.ok("41", "every row is Dry run with 0 attempts and no next attempt (nothing Queued / Sending / Sent)", bad.is_empty(), format!("{:?}", bad));
    r.ok("41", "the Administrator is not a recipient of any workflow email", !all.iter().any(|o| o.to.iter().chain(o.cc.iter()).any(|a| a == ADMIN_EMAIL)), "");
    let dupes = int("SELECT COUNT(*) FROM (SELECT dedupe_key FROM email_outbox GROUP BY dedupe_key HAVING COUNT(*) > 1)", &[]);
    r.eq("42", "no dedupe_key appears twice in the outbox", dupes, Some(0));
}

// ================================================================ 46: Administrator only

fn c46_admin_only(r: &mut Run, w: &W) {
    let settings = || rows("SELECT key, value FROM email_settings ORDER BY key", &[]);
    let (n0, s0, m0) = (ob_count(), settings(), int("SELECT COUNT(*) FROM email_mode_log", &[]));
    let others = rows("SELECT id, name, role FROM app_users WHERE role <> 'Administrator' ORDER BY id", &[]);
    for u in &others {
        let id: i64 = u[0].parse().unwrap();
        let who = format!("{} ({})", u[1], u[2]);
        let res: Vec<(&str, Result<String, String>)> = vec![
            ("get_outbox", mail::get_outbox(id, None, None).map(|v| format!("{} rows", v.rows.len()))),
            ("send_admin_test_email", mail::send_admin_test_email(id, vec!["mms-e2e-test@sprint-ae.com".into()], vec![], vec![], None, None)),
            ("get_mail_mode", mail::get_mail_mode(id).map(|m| m.mode)),
            // A harmless target mode: if the guard were broken this would not be Live.
            ("set_mail_mode", mail::set_mail_mode(id, "Redirect".into(), vec![])),
            ("get_email_sender_settings", mail::get_email_sender_settings(id).map(|_| "returned settings".to_string())),
            // No secret is passed: only the admin guard is exercised; Credential Manager is never touched.
            ("save_email_sender_settings", mail::save_email_sender_settings(id, "00000000-0000-0000-0000-000000000001".into(), "00000000-0000-0000-0000-000000000002".into(), "mms@sprint-hq.com".into(), None)),
            ("retry_outbox_email", mail::retry_outbox_email(id, 1)),
            ("cancel_outbox_email", mail::cancel_outbox_email(id, 1)),
            ("set_outbox_paused", mail::set_outbox_paused(id, false)),
        ];
        for (cmd, res) in res {
            let refused = matches!(&res, Err(e) if e.contains("Only the Administrator"));
            r.ok("46", &format!("{} refused for {}", cmd, who), refused, format!("{:?}", res));
        }
    }
    r.eq("46", "nothing queued by the refused calls", ob_count(), n0);
    r.eq("46", "email settings unchanged (Mail mode still Dry run, outbox still paused)", settings(), s0);
    r.eq("46", "no Mail mode change logged", int("SELECT COUNT(*) FROM email_mode_log", &[]), m0);
    let ok = mail::get_outbox(w.admin, None, None).map(|v| (v.mail_mode, v.rows.len()));
    r.ok("46", "control: the Administrator can read the outbox", ok.is_ok(), format!("{:?}", ok));
    r.note("46", "8.11-8.13 = No: there are no manual Send buttons; the Administrator-only commands above are the email entry points that remain.");
    r.note("46", "get_ / save_email_sender_settings check the Administrator before opening Windows Credential Manager (mail.rs require_admin is their first step), so these calls never touched the secret.");
}

// ================================================================ 43 / 44: worker outcomes on fixture rows (no sending)

fn fixture(event: &str, status: &str, attempts: i64) -> i64 {
    ex(
        "INSERT INTO email_outbox (dedupe_key, event, record_type, record_id, to_addresses, cc_addresses, bcc_addresses, subject, body, status, mail_mode, is_test, attempts, created_at, sent_at)
         VALUES (?1, ?2, 'e2e_fixture', '0', ?3, '[]', '[]', 'e2e fixture (never sent)', 'e2e fixture row for the outbox tests; never sent.', ?4, 'Dry run', 1, ?5, strftime('%s','now'),
                 CASE WHEN ?4 = 'Sent' THEN strftime('%s','now') END)",
        &[&format!("e2e-fixture:{}", event), &format!("e2e-fixture-{}", event), &format!("[\"{}\"]", FIXTURE_TO), &status, &attempts],
    )
    .expect("fixture row");
    int("SELECT id FROM email_outbox WHERE dedupe_key = ?1", &[&format!("e2e-fixture:{}", event)]).unwrap()
}
fn row(id: i64) -> Option<Ob> {
    obs("id = ?1", &[&id]).into_iter().next()
}

fn c43_retry_after_failure(r: &mut Run) {
    let now = now_secs();
    // Pure rules first.
    let retry = |after: Option<u64>| mail::SendError { retryable: true, retry_after_secs: after, message: "Simulated network failure (e2e, nothing sent)".into() };
    let o1 = mail::outcome_after_attempt(1, &Err(retry(None)), now);
    r.eq("43", "1st retryable failure -> Queued, retry in 60 s", (o1.status, o1.next_attempt_at), ("Queued", Some(now + 60)));
    let o3 = mail::outcome_after_attempt(3, &Err(retry(None)), now);
    r.eq("43", "3rd retryable failure -> Queued, retry in 240 s (back-off)", (o3.status, o3.next_attempt_at), ("Queued", Some(now + 240)));
    let ora = mail::outcome_after_attempt(1, &Err(retry(Some(120))), now);
    r.eq("43", "Retry-After 120 is respected", ora.next_attempt_at, Some(now + 120));
    let olast = mail::outcome_after_attempt(mail::MAX_ATTEMPTS, &Err(retry(None)), now);
    r.eq("43", "after MAX_ATTEMPTS tries -> Failed", olast.status, "Failed");
    let ofatal = mail::outcome_after_attempt(1, &Err(mail::SendError { retryable: false, retry_after_secs: None, message: "fatal".into() }), now);
    r.eq("43", "non-retryable failure -> Failed at once", ofatal.status, "Failed");

    // The database path the worker takes, without the network: claim (Queued -> Sending,
    // attempts + 1, same SQL as claim_next), a simulated retryable failure, then record the
    // outcome with the same SQL as record_outcome.
    let id = fixture("t5", "Queued", 0);
    let claimed = ex("UPDATE email_outbox SET status = 'Sending', attempts = attempts + 1 WHERE id = ?1 AND status = 'Queued'", &[&id]).unwrap_or(0);
    let now = now_secs();
    let o = mail::outcome_after_attempt(1, &Err(retry(None)), now);
    let _ = ex(
        "UPDATE email_outbox SET status = ?2, next_attempt_at = ?3, last_error = ?4, sent_at = COALESCE(?5, sent_at) WHERE id = ?1",
        &[&id, &o.status, &o.next_attempt_at.map(|n| n.to_string()), &o.last_error, &Option::<String>::None],
    );
    let x = row(id).unwrap();
    r.eq("43", "fixture claimed once", claimed, 1);
    r.eq("43", "after a retryable failure the row is Queued with 1 attempt", (x.status.clone(), x.attempts), ("Queued".to_string(), 1));
    let next: i64 = x.next_attempt_at.parse().unwrap_or(0);
    r.ok("43", "next_attempt_at is later than now", next > now, format!("next {} now {}", next, now));
    mail::hold_interrupted_sends();
    r.eq("43", "start-up hold (same process) leaves a Queued row Queued", row(id).map(|x| x.status), Some("Queued".to_string()));
    r.ev("43", format!("fixture #{} to {} : status {}, attempts {}, next_attempt_at {} (now {}), last_error {:?}", id, FIXTURE_TO, x.status, x.attempts, x.next_attempt_at, now, x.last_error));
    r.note("43", "Restart part: email_part1_restart reopens the database in a new process and checks this row again.");
    // Remember it for the restart test.
    let _ = id;
}

fn c44_crash_hold(r: &mut Run, w: &W) {
    let y = fixture("a23-sending", "Sending", 1);
    mail::hold_interrupted_sends();
    let yr = row(y).unwrap();
    r.eq("44", "row left Sending becomes Check needed after hold_interrupted_sends()", yr.status.clone(), "Check needed".to_string());
    r.ok("44", "Check needed row says MMS closed while sending", yr.last_error.contains("MMS closed while this email was being sent"), yr.last_error.clone());
    let res = mail::retry_outbox_email(w.admin, y);
    let yr = row(y).unwrap();
    r.ok("44", "retry_outbox_email accepted", res.is_ok(), format!("{:?}", res));
    r.eq("44", "after Retry: Queued with 0 attempts and no next attempt time", (yr.status.clone(), yr.attempts, yr.next_attempt_at.clone()), ("Queued".to_string(), 0, String::new()));
    let res = mail::cancel_outbox_email(w.admin, y);
    r.ok("44", "cancel_outbox_email accepted", res.is_ok(), format!("{:?}", res));
    r.eq("44", "after Cancel: Cancelled", row(y).map(|x| x.status), Some("Cancelled".to_string()));
    r.ok("44", "a Cancelled row cannot be retried or cancelled again", mail::retry_outbox_email(w.admin, y).is_err() && mail::cancel_outbox_email(w.admin, y).is_err(), "");

    let z = fixture("a23-sent", "Sent", 1);
    let rr = mail::retry_outbox_email(w.admin, z);
    let cr = mail::cancel_outbox_email(w.admin, z);
    r.ok("44", "Retry refused on a Sent row", rr.is_err(), format!("{:?}", rr));
    r.ok("44", "Cancel refused on a Sent row", cr.is_err(), format!("{:?}", cr));
    r.eq("44", "Sent row unchanged", row(z).map(|x| (x.status, x.attempts)), Some(("Sent".to_string(), 1)));
    // Also on a Dry run workflow row: Cancel is allowed (it is not sent), Retry is not.
    if let Some(d) = obs("status = 'Dry run' AND event = 'report-closed'", &[]).into_iter().next() {
        let rr = probe_rollback(|| mail::retry_outbox_email(w.admin, d.id));
        r.ok("44", "Retry refused on a Dry run row (only Failed / Check needed)", rr.is_err(), format!("{:?}", rr));
    }
    r.ev("44", format!("fixture #{}: Sending -> Check needed -> Queued(0) -> Cancelled; fixture #{}: Sent, Retry {:?}, Cancel {:?}", y, z, rr, cr));
    // The fixtures were never real emails: remove them so the database ends with Dry run rows only.
    let _ = ex("DELETE FROM email_outbox WHERE id IN (?1, ?2)", &[&y, &z]);
    r.eq("44", "fixture rows removed", obs("id IN (?1, ?2)", &[&y, &z]).len(), 0);
}

// ================================================================ 37 (B14): email steps in the app log

fn log_text() -> String {
    let mut files: Vec<PathBuf> = std::fs::read_dir("logs").map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    files.sort();
    files.iter().filter_map(|p| std::fs::read_to_string(p).ok()).collect::<Vec<_>>().join("\n")
}
/// The Support viewer's line format (bundleFormat.ts LINE_RE), checked by hand (no regex crate).
fn viewer_format(l: &str) -> bool {
    let b = l.as_bytes();
    if b.len() < 24 {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(|c| c.is_ascii_digit());
    let date_ok = digits(0..4) && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10) && b[10] == b' '
        && digits(11..13) && b[13] == b':' && digits(14..16) && b[16] == b':' && digits(17..19);
    let mut rest = &l[19..];
    if let Some(ms) = rest.strip_prefix('.') {
        rest = ms.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let rest = rest.strip_prefix(" UTC").unwrap_or(rest);
    date_ok && ["INFO", "WARN", "ERROR", "PANIC"].iter().any(|lv| rest.starts_with(&format!(" {} [", lv)))
}
/// A full address: '@' with a real local part before it (a masked "*@domain" is fine).
fn full_address(l: &str) -> Option<String> {
    let c: Vec<char> = l.chars().collect();
    for (j, ch) in c.iter().enumerate() {
        if *ch == '@' && j > 0 {
            let p = c[j - 1];
            if (p.is_ascii_alphanumeric() || "._%+-'".contains(p)) && !(p == '*' ) {
                let from = j.saturating_sub(20);
                return Some(c[from..(j + 20).min(c.len())].iter().collect());
            }
        }
    }
    None
}
/// Anything that looks like a secret or token: a long unbroken run of key characters.
fn secret_like(l: &str) -> Option<String> {
    for w in l.split(|ch: char| !(ch.is_ascii_alphanumeric() || "_~.-+/=".contains(ch))) {
        if w.len() >= 32 && w.chars().filter(|c| c.is_ascii_digit()).count() >= 3 && w.chars().any(|c| c.is_ascii_alphabetic()) {
            return Some(w.to_string());
        }
    }
    for bad in ["client_secret", "access_token", "Bearer ", "eyJ", "Authorization"] {
        if l.contains(bad) {
            return Some(bad.to_string());
        }
    }
    None
}

fn c37_email_log(r: &mut Run, w: &W) {
    let text = log_text();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let email_lines: Vec<&str> = lines.iter().copied().filter(|l| l.contains("[rust] EMAIL ")).collect();
    r.ev("37", format!("test log: {} lines, {} EMAIL lines", lines.len(), email_lines.len()));
    for l in email_lines.iter().take(6) {
        r.ev("37", l.to_string());
    }

    // Format: every line can be read by the Support viewer (the old "WARN EMAIL ..." could not).
    let bad_format: Vec<&&str> = lines.iter().filter(|l| !viewer_format(l)).collect();
    r.ok("37", "every log line is in the Support viewer format (<time> <LEVEL> [rust] ...)", bad_format.is_empty(), format!("{:?}", bad_format.iter().take(3).collect::<Vec<_>>()));

    // (a) Each queued email has its Queued line, with the status, mode and domains.
    let rows = obs("dedupe_key NOT LIKE 'e2e-fixture%'", &[]);
    let mut missing = vec![];
    for o in &rows {
        let want = format!("EMAIL queued #{} event={} status={} mode={} to={} cc={}", o.id, o.event, o.status, o.mode, mail::domains(&o.to), mail::domains(&o.cc));
        if !email_lines.iter().any(|l| l.contains(&want)) {
            missing.push(want);
        }
    }
    r.ok("37", &format!("(a) all {} outbox rows have their 'EMAIL queued' line (id, event, status, mode, domains)", rows.len()), missing.is_empty(), format!("{:?}", missing.iter().take(3).collect::<Vec<_>>()));
    let queued_lines = email_lines.iter().filter(|l| l.contains("EMAIL queued #")).count();
    r.eq("37", "(a) exactly one 'EMAIL queued' line per row (repeats and rolled-back probes add none)", queued_lines, rows.len());
    r.ok("37", "(a) workflow emails say test=no, the Administrator's test emails test=yes", email_lines.iter().filter(|l| l.contains("EMAIL queued #")).all(|l| l.ends_with(" test=no") || (l.contains("event=test-") && l.ends_with(" test=yes"))), "");

    // (b) Nothing private: no full address, subject, body, secret or token.
    let addr: Vec<String> = lines.iter().filter_map(|l| full_address(l)).collect();
    r.ok("37", "(b) no line contains a full email address", addr.is_empty(), format!("{:?}", addr.iter().take(3).collect::<Vec<_>>()));
    let mut leaked = vec![];
    for o in obs("1 = 1", &[]) {
        let subj = o.subject.trim_start_matches(mail::TEST_TAG).trim();
        if subj.len() >= 12 && text.contains(subj) {
            leaked.push(format!("subject of #{}", o.id));
        }
        for bl in o.body.lines().map(str::trim).filter(|b| b.len() >= 20) {
            if text.contains(bl) {
                leaked.push(format!("body line of #{}: {:?}", o.id, &bl[..bl.len().min(40)]));
            }
        }
    }
    r.ok("37", "(b) no subject or body text of any outbox row is in the log", leaked.is_empty(), format!("{:?}", leaked.iter().take(3).collect::<Vec<_>>()));
    let secret: Vec<String> = lines.iter().filter_map(|l| secret_like(l)).collect();
    r.ok("37", "(b) nothing that looks like a secret or token", secret.is_empty(), format!("{:?}", secret.iter().take(3).collect::<Vec<_>>()));
    r.ok("37", "(b) the test marker text is not in the log either", !text.contains(mail::TEST_LINE), "");

    // Queue problems (33.11 probes) are now readable WARN lines.
    r.ok("37", "the 33.11 probes wrote readable 'WARN [rust] EMAIL queue failed' lines", email_lines.iter().any(|l| l.contains(" WARN [rust] EMAIL queue failed: event=")), "");
    // Administrator actions and start-up hold (from setup and 44).
    for (what, needle) in [
        ("Mail mode change", "EMAIL mail mode Redirect -> Dry run, pilot list 0 (-) (user "),
        ("Pause", "EMAIL outbox paused (user "),
        ("start-up hold (44)", " WARN [rust] EMAIL interrupted sends held as Check needed: 1"),
        ("Retry (44)", "EMAIL admin retry #"),
        ("Cancel (44)", "EMAIL admin cancel #"),
    ] {
        r.ok("37", &format!("line for {}", what), email_lines.iter().any(|l| l.contains(needle)), needle);
    }
    r.ok("37", "refused Administrator actions (46) wrote no EMAIL admin lines for other users", !email_lines.iter().any(|l| (l.contains("EMAIL admin") || l.contains("EMAIL outbox") || l.contains("EMAIL mail mode")) && !l.contains(&format!("(user {})", w.admin))), "");

    // (c) Send outcomes (no sending: log_attempt_outcome is fed a simulated result).
    let now = now_secs();
    let busy = mail::SendError { retryable: true, retry_after_secs: Some(120), message: "Microsoft Graph is busy (503).".into() };
    let o = mail::outcome_after_attempt(2, &Err(busy.clone()), now);
    mail::log_attempt_outcome(990001, 2, &Err(busy), &o, 850, now);
    let rbac = mail::SendError { retryable: false, retry_after_secs: None, message: "Tenant 2 refused to send as mms@sprint-hq.com (403). Check the Exchange RBAC role assignment for MMS Mailer (Runbook). ErrorAccessDenied: Access to OData is disabled for user@sprint-ae.com".into() };
    let o2 = mail::outcome_after_attempt(1, &Err(rbac.clone()), now);
    mail::log_attempt_outcome(990002, 1, &Err(rbac), &o2, 410, now);
    let o3 = mail::outcome_after_attempt(1, &Ok(()), now);
    mail::log_attempt_outcome(990003, 1, &Ok(()), &o3, 640, now);
    let after = log_text();
    let find = |id: &str| after.lines().find(|l| l.contains(id)).unwrap_or("").to_string();
    let l1 = find("#990001 ");
    let next = format!("next={} (in 120 s)", crate::diag::utc_text(now + 120));
    r.ok("37", "(c) retryable failure: WARN line with try, retryable=yes, next attempt time, status Queued, safe reason",
        l1.contains(" WARN [rust] EMAIL send failed #990001 try=2 retryable=yes ") && l1.contains(&next) && l1.contains("status=Queued reason=Microsoft Graph is busy (503)."), l1.clone());
    let l2 = find("#990002 ");
    r.ok("37", "(c) non-retryable 403: WARN line, retryable=no, next=none, status Failed, reason with addresses masked",
        l2.contains(" WARN [rust] EMAIL send failed #990002 try=1 retryable=no next=none status=Failed reason=Tenant 2 refused to send as *@sprint-hq.com (403).")
            && !l2.contains("mms@") && !l2.contains("user@"), l2.clone());
    let l3 = find("#990003 ");
    r.ok("37", "Sent: INFO line with try and duration", l3.contains(" INFO [rust] EMAIL sent #990003 try=1 ms=640"), l3.clone());
    r.ev("37", l1);
    r.ev("37", l2);
    r.ev("37", l3);

    // Safety net for every log line (diag::write_lines), e.g. a screen error that quotes an address.
    crate::diag::write_lines(&["2026-12-04 10:00:00.000 ERROR [Outbox] Command send_admin_test_email: Not allowed: someone.else@gmail.com. MMS only sends to sprint-ae.com".to_string()]);
    let after = log_text();
    let l4 = after.lines().rev().find(|l| l.contains("Command send_admin_test_email: Not allowed:")).unwrap_or("").to_string();
    r.ok("37", "any line written to the log keeps only the domain of an address", l4.contains("Not allowed: *@gmail.com.") && !l4.contains("someone.else"), l4);
}

fn probe_rollback<R>(f: impl FnOnce() -> R) -> R {
    let _ = batch("SAVEPOINT e2e_probe;");
    let out = f();
    let _ = batch("ROLLBACK TO e2e_probe; RELEASE e2e_probe;");
    out
}

// ================================================================ the runs

fn email_dir() -> PathBuf {
    repo_root().join("e2e/run/email")
}

#[test]
#[ignore]
fn email_part1_main() {
    let root = repo_root();
    let (rs, rm, rh) = real_db_state();
    let dir = email_dir();
    std::fs::create_dir_all(dir.join("logs")).unwrap();
    for f in ["assets.db", "assets.db-wal", "assets.db-shm", "main_results.json"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    for f in std::fs::read_dir(dir.join("logs")).unwrap().flatten() {
        let _ = std::fs::remove_file(f.path());
    }
    std::fs::copy(root.join("e2e/run/assets.start.db"), dir.join("assets.db")).expect("e2e/run/assets.start.db must exist");
    assert_ne!(real_db().canonicalize().unwrap(), dir.join("assets.db").canonicalize().unwrap());
    std::env::set_current_dir(&dir).unwrap();

    let mut r = Run { real_db_size: rs, real_db_modified: rm, real_db_sha256: rh, ..Default::default() };

    // Hard rule 1: Dry run before the first action (through the app's own command), and the
    // outbox paused as a second safety net.
    let admin = uid(ADMIN);
    let m = mail::set_mail_mode(admin, "Dry run".into(), vec![]);
    let p = mail::set_outbox_paused(admin, true);
    let mode = { let c = get_connection().unwrap(); mail::current_mail_mode(&c) };
    assert_eq!(mode, "Dry run", "Mail mode must be Dry run before any action ({:?})", m);
    assert!(p.is_ok(), "pause outbox: {:?}", p);
    r.ok("setup", "Mail mode Dry run and outbox paused before the first action", true, format!("{:?} / {:?}", m, p));
    r.eq("setup", "outbox empty at start", ob_count(), 0);
    let snap = snapshot();
    r.ok("setup", "workflow snapshot queries all valid", !snap.contains("ERROR"), snap.lines().filter(|l| l.starts_with("ERROR")).collect::<Vec<_>>().join(" | "));
    setup_users(&mut r);
    r.warn_lines_before = warn_lines();

    let mut w = W {
        admin,
        sug: uid(SUG),
        abd: uid(ABD),
        dis: uid(DIS),
        kam: uid(KAM),
        rsdm: uid(RSDM.0),
        asset1: int("SELECT id FROM assets WHERE asset_code = 'ASSET1'", &[]).unwrap(),
        ctu: int("SELECT id FROM mri_templates WHERE template_name = 'COILED TUBING UNIT'", &[]).unwrap(),
        pump: int("SELECT id FROM mri_templates WHERE template_name = 'PUMP UNIT'", &[]).unwrap(),
        rid: 0, bv_tci: 0, ag_tci: 0, bv: 0, ag: 0, bv_rect: 0, moc: 0, moc_ref: String::new(), rem1: 0,
    };

    let steps: Vec<(&str, fn(&mut Run, &mut W))> = vec![
        ("33.1 submitted", c33_1_submitted),
        ("33.8 edited after submission", c33_8_report_edited),
        ("33.2 escalated", c33_2_escalated),
        ("33.4 fault reminder", c33_4_fault_reminder),
        ("33.9 MOC recorded", c33_9_moc_recorded),
        ("33.9 MOC revoked", c33_9_moc_revoked),
        ("33.3 fault decision", c33_3_fault_decision),
        ("33.5 repair assigned", c33_5_repair_assigned),
        ("33.6 repair verified", c33_6_repair_verified),
        ("33.7 closed", c33_7_closed),
        ("33.10 template workflow", c33_10_template_workflow),
    ];
    for (name, f) in steps {
        println!("\n== {}", name);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut r, &mut w)));
        if let Err(e) = res {
            let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or("panic".into());
            println!("  BLOCKED: {}", msg);
            let item = name.split(' ').next().unwrap();
            r.it(item).blocked = Some(msg);
        }
    }
    println!("\n== 41 all events");
    c41_dry_run_all_events(&mut r);
    println!("\n== 46 Administrator only");
    c46_admin_only(&mut r, &w);
    println!("\n== 43 retry after failure");
    c43_retry_after_failure(&mut r);
    r.fixture_t5_id = int("SELECT id FROM email_outbox WHERE dedupe_key = 'e2e-fixture:t5'", &[]).unwrap_or(0);
    r.fixture_t5_next_attempt_at = one("SELECT next_attempt_at FROM email_outbox WHERE id = ?1", &[&r.fixture_t5_id]).unwrap_or_default();
    println!("\n== 44 crash hold");
    c44_crash_hold(&mut r, &w);
    r.warn_lines_after = warn_lines();
    println!("\n== 37 email steps in the app log");
    c37_email_log(&mut r, &w);

    // Safety: apart from the 43 fixture (checked and removed by the restart test), every row is
    // a Dry run row that was never attempted.
    let unsafe_rows = obs("dedupe_key <> 'e2e-fixture:t5' AND (status <> 'Dry run' OR attempts <> 0)", &[]);
    r.ok("safety", "no row other than the 43 fixture left Dry run or was attempted", unsafe_rows.is_empty(), format!("{:?}", unsafe_rows.iter().map(short).collect::<Vec<_>>()));
    r.eq("safety", "no row Sending or Sent", obs("status IN ('Sending', 'Sent')", &[]).len(), 0);
    { let c = get_connection().unwrap(); let _ = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())); }

    std::fs::write(dir.join("main_results.json"), serde_json::to_string_pretty(&r).unwrap()).unwrap();
    let fails: usize = r.items.iter().map(|i| i.checks.iter().filter(|c| !c.ok).count()).sum();
    let total: usize = r.items.iter().map(|i| i.checks.len()).sum();
    println!("\nmain: {} checks, {} failed, blocked steps: {:?}", total, fails, r.items.iter().filter(|i| i.blocked.is_some()).map(|i| i.item.clone()).collect::<Vec<_>>());
    let (s2, m2, h2) = real_db_state();
    println!("real assets.db unchanged: {}", (s2, &m2, &h2) == (r.real_db_size, &r.real_db_modified, &r.real_db_sha256));
    assert_eq!((s2, m2, h2), (r.real_db_size, r.real_db_modified.clone(), r.real_db_sha256.clone()), "the real assets.db changed");
}

#[test]
#[ignore]
fn email_part1_restart() {
    let dir = email_dir();
    let mut r: Run = serde_json::from_str(&std::fs::read_to_string(dir.join("main_results.json")).expect("run email_part1_main first")).unwrap();
    assert_ne!(real_db().canonicalize().unwrap(), dir.join("assets.db").canonicalize().unwrap());
    std::env::set_current_dir(&dir).unwrap();

    // A new process: this is the first open of the database since main finished ("restart").
    println!("\n== 43 after restart");
    let id = r.fixture_t5_id;
    let mode = { let c = get_connection().unwrap(); mail::current_mail_mode(&c) };
    r.eq("43", "after restart: Mail mode still Dry run", mode, "Dry run".to_string());
    let x = row(id);
    r.eq("43", "after restart: fixture still Queued, 1 attempt, same next_attempt_at",
        x.as_ref().map(|x| (x.status.clone(), x.attempts, x.next_attempt_at.clone())),
        Some(("Queued".to_string(), 1, r.fixture_t5_next_attempt_at.clone())));
    mail::hold_interrupted_sends(); // what MMS does at start (before its worker, which is NOT started here)
    r.eq("43", "after restart + start-up hold: still Queued (only Sending rows are held)", row(id).map(|x| x.status), Some("Queued".to_string()));
    let _ = ex("DELETE FROM email_outbox WHERE id = ?1", &[&id]);
    r.eq("43", "fixture removed", row(id).is_none(), true);

    println!("\n== final safety");
    let all = obs("1 = 1", &[]);
    let bad: Vec<String> = all.iter().filter(|o| o.status != "Dry run" || o.attempts != 0).map(short).collect();
    r.ok("safety", "final: every outbox row is Dry run with 0 attempts", bad.is_empty(), format!("{} rows; bad {:?}", all.len(), bad));
    r.eq("safety", "final: Mail mode Dry run", { let c = get_connection().unwrap(); mail::current_mail_mode(&c) }, "Dry run".to_string());
    let (s2, m2, h2) = real_db_state();
    let unchanged = (s2, &m2, &h2) == (r.real_db_size, &r.real_db_modified, &r.real_db_sha256);
    r.ok("safety", "real assets.db unchanged (size, modified time, SHA-256)", unchanged, format!("{} bytes, {}, {}", s2, m2, h2));
    { let c = get_connection().unwrap(); let _ = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())); }

    // A29 from 42 and 44.
    let pass = |r: &Run, i: &str| r.items.iter().find(|x| x.item == i).map_or(false, |x| x.blocked.is_none() && !x.checks.is_empty() && x.checks.iter().all(|c| c.ok));
    let (p42, p44) = (pass(&r, "42"), pass(&r, "44"));
    r.ok("A29", "42 (duplicates) passed", p42, "");
    r.ok("A29", "44 (crash hold / retry / cancel) passed", p44, "");
    r.note("A29", if p42 && p44 {
        "Duplicate-send guard holds: the UNIQUE dedupe_key keeps one row per event step (repeats and re-notifies add nothing, legitimate repeats such as a second reminder get their own key), an email interrupted mid-send is held as Check needed and never re-sent on its own, and Retry/Cancel never touch a Sent row."
    } else {
        "Duplicate-send guard NOT confirmed: see the failed checks in 42 / 44."
    });

    write_csv(&r);
    std::fs::write(dir.join("main_results.json"), serde_json::to_string_pretty(&r).unwrap()).unwrap();
    let fails: usize = r.items.iter().map(|i| i.checks.iter().filter(|c| !c.ok).count()).sum();
    println!("\nrestart: total checks {}, failed {}", r.items.iter().map(|i| i.checks.len()).sum::<usize>(), fails);
    assert!(unchanged, "the real assets.db changed");
}

fn csv(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\"").replace(['\r', '\n'], " "))
}

fn write_csv(r: &Run) {
    let order = ["33.1", "33.2", "33.3", "33.4", "33.5", "33.6", "33.7", "33.8", "33.9", "33.10", "33.11", "41", "42", "43", "44", "46", "A29", "37", "40", "setup", "safety"];
    let date = today("");
    let mut out = String::from("item,status,checks,evidence,notes,proposed fix,date\r\n");
    // Item 69 was done outside this test (Phase 1 of EMAIL_TESTS_BRIEF.md); kept here so a re-run
    // reproduces the whole file.
    out.push_str(&format!("{},Pass,{},{},{},{},{}\r\n", csv("69"),
        csv("mri_matrix_backend.rs compiles: ok; prep_clean_db.rs compiles: ok; mri_matrix_backend runs (93 Pass / 4 Fail / 7 UI only, see 40): ok; no check or expected result changed: ok"),
        csv("Inputs added only: set_mri_fault_approval_decision rectifier_user_id = None; MriFaultRectificationUpdate awaited_part = None, assigned_technician_user_id = None; verify_mri_fault_rectification action_taken = test text (Action Taken is now checked before the function-test / repair-date rules, so a non-empty text keeps each refusal check on its own rule); purge_mri_reports admin user id + MOC reference + approver. Test setup added: Mail mode Dry run before the first action and an end-of-run outbox safety assertion."),
        csv("prep_clean_db compiled but not run (it rebuilds e2e/run/assets.start.db). The include!/mod lookup problem in the brief did not occur."),
        csv(""), date));
    let extra = |item: &str| -> (&str, &str) {
        match item {
            "33.5" => ("Normal use: assign at decision -> Disantha emailed; change to Abdulla -> Abdulla emailed; same person saved again -> no email. Edge case (two assignees within the same second) failed on the first run on 4 Dec (the dedupe step was assigned_at only); fixed with Jess's approval in mail.rs compose_repair_assigned (step = assigned_at + assignee user id) and now passes.",
                       "Applied 4 Dec 2026 (approved by Jess, option a): mail.rs compose_repair_assigned step = format!(\"{}:{}\", assigned_at, assignee id). No other app change."),
            "33.9" => ("", "None. Decision 4 Dec 2026: no separate email when MMS closes an exemption automatically (Manual 6.1.5); the test checks that none is sent."),
            "40" => ("Email walk: every step returned the same message as before and saved the same data (also checked with the outbox missing/locked, 33.11). No success message in lib.rs changed since 257b81a (before the email work). Backend matrix (mri_matrix_backend, Dry run, re-run after the 33.5 fix with identical results): 93 Pass, 4 Fail, 7 UI only vs 97 Pass, 7 UI only on 7 Nov; the 4 differences are not caused by email: S4 and G6 Administrator now holds review permissions (40adcb8, 24 Nov, Tier 0 full access), G3 header locked after submit (f974493, 23 Nov, FB-006), S5 CA running value 27 = days since the 7 Nov starting database. Matrix run created 46 outbox rows, all Dry run, 0 attempts.",
                     "No app fix. Update the test matrix expectations for S4, G6 (Administrator full access) and G3 (header locked after submit); re-run prep_clean_db or accept CA days for S5 (Jess to decide)."),
            "37" => ("Brief B (step 37, B14): every email step writes one line to the app log in the Support viewer format; recipient domains with counts only. The Support viewer's Action replay shows EMAIL lines (SupportViewer.tsx). Sending itself is checked by Jess (Brief B Phase 3).", ""),
            _ => ("", ""),
        }
    };
    for name in order {
        let Some(i) = r.items.iter().find(|x| x.item == name) else { continue };
        let status = if i.blocked.is_some() || i.checks.is_empty() {
            "Blocked"
        } else if i.checks.iter().all(|c| c.ok) {
            "Pass"
        } else {
            "Fail"
        };
        let checks = i.checks.iter().map(|c| format!("{}: {}{}", c.label, if c.ok { "ok" } else { "FAIL" }, if c.ok { String::new() } else { format!(" ({})", c.detail) })).collect::<Vec<_>>().join("; ");
        let (pre, fix) = extra(name);
        let mut notes = format!("{} {}", pre, i.notes.join(" ")).trim().to_string();
        if let Some(b) = &i.blocked {
            notes = format!("BLOCKED: {} {}", b, notes);
        }
        out.push_str(&format!("{},{},{},{},{},{},{}\r\n", csv(name), status, csv(&checks), csv(&i.evidence.join(" | ")), csv(&notes), csv(fix), date));
    }
    let path = repo_root().join("e2e/results/email_part1.csv");
    std::fs::write(&path, out).unwrap();
    println!("wrote {}", path.display());
}
