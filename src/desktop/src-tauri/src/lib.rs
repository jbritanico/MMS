use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

// Support bundle file format (.mmsbundle). Used by "Send to IT" and the Support viewer.
#[allow(dead_code)]
mod bundle;
// Support and debugging helpers: app log, system info, Check my data, report export, crash detection.
mod diag;
// Email notifications: outbox keys and (later) the tenant 2 mail client.
#[allow(dead_code)]
mod mail;

const BROWSABLE_TABLES: [&str; 25] = [
    "assets",
    "template_components",
    "maintenance_triggers",
    "checklist_databank",
    "checklist_sections",
    "asset_types",
    "header_field_catalog",
    "mid_field_catalog",
    "footer_field_catalog",
    "mri_templates",
    "template_header_fields",
    "template_checklist_items",
    "template_mid_fields",
    "template_footer_fields",
    "template_drawings",
    "template_drawing_hotspots",
    "template_drawing_hotspot_items",
    "mri_reports",
    "mri_report_header_values",
    "mri_report_checklist_results",
    "mri_report_mid_values",
    "mri_report_footer_values",
    "mri_report_attachments",
    "lookups",
    "sqlite_sequence",
];

fn sqlite_value_to_json(v: rusqlite::types::ValueRef) -> serde_json::Value {
    match v {
        rusqlite::types::ValueRef::Null => serde_json::Value::Null,
        rusqlite::types::ValueRef::Integer(i) => serde_json::Value::from(i),
        rusqlite::types::ValueRef::Real(f) => serde_json::Value::from(f),
        rusqlite::types::ValueRef::Text(t) => {
            serde_json::Value::from(String::from_utf8_lossy(t).to_string())
        }
        rusqlite::types::ValueRef::Blob(_) => serde_json::Value::from("<binary>"),
    }
}

fn chrono_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    secs.to_string()
}

#[derive(Serialize, Deserialize)]
struct Asset {
    id: Option<i64>,
    asset_code: String,
    asset_description: String,
    country: String,
    service_line: String,
    active: bool,
    service_asset: bool,
    vehicle: bool,
    mr_last_action: String,
    last_action_by: String,
    last_action_dt: String,
    asset_type_id: Option<i64>,
    client: String,
    #[serde(default)]
    tag_status: Option<String>,
    // Why the unit currently carries its Red/Yellow/Green tag (Manual 8.1: the status and
    // applicable reason shall be documented). Written only by set_asset_tag.
    #[serde(default)]
    tag_reason: Option<String>,
    // FB-018: this unit's own MR-I template (a unit variant of its kind); None = the kind's standard.
    #[serde(default)]
    mri_template_id: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct Trigger {
    id: i64,
    asset_id: i64,
    mr_level: String,
    trigger_type: String,
    enabled: bool,
    interval_value: i64,
    warning_value: i64,
    running_value: i64,
    tally_value: i64,
}

const MR_LEVELS: [&str; 2] = ["MR-II", "MR-III"];
const TRIGGER_TYPES: [&str; 5] = ["OH", "CA", "KM", "RIF", "EH"];

// TEMPORARY: hardcoded encryption key. Once Entra ID auth exists, this should
// be replaced with a key derived from the signed-in user's session, or at minimum
// moved to OS-level secure storage (Windows Credential Manager) instead of source code.
const DB_ENCRYPTION_KEY: &str = "sprint-mms-dev-key-change-before-production-834792F1=3#";

// Renamed from the original get_connection() -- opens a brand-new SQLite connection,
// derives the SQLCipher encryption key (deliberately slow, by design), and runs the
// full schema migration below. This now only runs ONCE per app run; see the cached
// get_connection() wrapper right after this function's closing brace.
// Where the database file lives. Set once at start-up (see resolve_db_path, called from run()).
// Anything that runs without that start-up step, such as the Rust tests, falls back to
// "assets.db" in the current folder, exactly as before.
static DB_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();

fn db_path() -> std::path::PathBuf {
    DB_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| std::path::PathBuf::from("assets.db"))
}

// Installed (release) builds keep the database in the user's local app-data folder,
// e.g. %LOCALAPPDATA%\com.sprintogs.mms\assets.db, so it survives updates and uninstall.
// On the very first start, the starting database bundled with the installer
// (resources/beta-start.db) is copied there; an existing database is never overwritten.
// Development builds (cargo tauri dev) keep using assets.db in the folder the app is
// started from, so the developer's own database is unchanged.
fn resolve_db_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri::Manager;
    if cfg!(debug_assertions) {
        return Ok(std::path::PathBuf::from("assets.db"));
    }
    let dir = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create the data folder: {e}"))?;
    let target = dir.join("assets.db");
    if !target.exists() {
        if let Ok(src) = app
            .path()
            .resolve("resources/beta-start.db", tauri::path::BaseDirectory::Resource)
        {
            if src.exists() {
                std::fs::copy(&src, &target)
                    .map_err(|e| format!("Could not copy the starting database: {e}"))?;
            }
        }
    }
    Ok(target)
}

fn open_and_migrate_connection() -> Result<Connection, String> {
    let conn = Connection::open(db_path()).map_err(|e| e.to_string())?;
    conn.pragma_update(None, "key", DB_ENCRYPTION_KEY)
        .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS asset_types (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            description TEXT NOT NULL UNIQUE,
            active INTEGER NOT NULL DEFAULT 1,
            created_by TEXT NOT NULL DEFAULT 'local user',
            created_date TEXT NOT NULL,
            updated_by TEXT NOT NULL DEFAULT 'local user',
            updated_date TEXT NOT NULL,
            icon TEXT NOT NULL DEFAULT 'equipment'
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS assets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_code TEXT NOT NULL,
            asset_description TEXT,
            country TEXT,
            service_line TEXT,
            active INTEGER,
            service_asset INTEGER,
            vehicle INTEGER,
            mr_last_action TEXT,
            last_action_by TEXT,
            last_action_dt TEXT,
            asset_type_id INTEGER,
            client TEXT,
            FOREIGN KEY (asset_type_id) REFERENCES asset_types(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_asset_code ON assets(asset_code)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: add tag_status to assets for databases created before the Red/Green
    // Tag workflow existed. NULL = not yet tagged by any MR-I fault outcome. This column
    // is only ever written by the fault-approval/rectification workflow (Critical closure
    // -> 'Red', rectification verified -> 'Green') -- never editable from the Asset
    // Registry edit form.
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(assets)")
            .map_err(|e| e.to_string())?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        if !cols.iter().any(|c| c == "tag_status") {
            conn.execute("ALTER TABLE assets ADD COLUMN tag_status TEXT", [])
                .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "tag_reason") {
            conn.execute("ALTER TABLE assets ADD COLUMN tag_reason TEXT", [])
                .map_err(|e| e.to_string())?;
        }
    }

    // Approved exemptions that allow a Red-tagged unit to be deployed (Manual 6.1.5): the
    // exemption goes through the MOC process and defines the equipment limitations, the
    // required controls, the validity period and the conditions for return to service.
    // Status: Active until revoked, or Closed automatically when the unit returns to Green.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS asset_moc_exemptions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_id INTEGER NOT NULL,
            moc_reference TEXT NOT NULL,
            approved_by TEXT NOT NULL,
            limitations TEXT NOT NULL,
            required_controls TEXT NOT NULL,
            valid_from TEXT NOT NULL,
            valid_until TEXT NOT NULL,
            return_conditions TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'Active',
            created_by TEXT,
            created_at TEXT NOT NULL,
            revoked_by TEXT,
            revoked_at TEXT,
            revoke_reason TEXT
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Positional components defined by an MR-I TEMPLATE (e.g. Left / Right pump, Front / Rear).
    // A template that lists components applies to every asset using it: the asset keeps one
    // Asset Code, tag and triggers, but each MR-I report is raised for one component
    // (mri_reports.component_id), so findings, faults, attachments and history stay separate
    // per component while remaining linked to the parent asset. Labels are free text chosen
    // by an administrator (suggestions come from the lookup criteria COMPONENT POSITION).
    // A template with no active component behaves exactly as before.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_components (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            label TEXT NOT NULL,
            display_order INTEGER NOT NULL DEFAULT 0,
            active INTEGER NOT NULL DEFAULT 1,
            created_by TEXT,
            created_at TEXT NOT NULL,
            UNIQUE(template_id, label),
            FOREIGN KEY (template_id) REFERENCES mri_templates(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Figure 4: a fault the field team repairs on site and function-tests is closed by them
    // without review. These columns are added to databases created before this existed
    // (the error from an already-present column is deliberately ignored).
    let _ = conn.execute(
        "ALTER TABLE mri_report_checklist_results ADD COLUMN repaired_on_site INTEGER NOT NULL DEFAULT 0",
        [],
    );
    // Figure 3: the Job Number is typed in offline and checked against the Job Service
    // Report once the app is online.
    let _ = conn.execute("ALTER TABLE mri_reports ADD COLUMN job_number_status TEXT", []);
    let _ = conn.execute("ALTER TABLE mri_reports ADD COLUMN job_number_checked_at TEXT", []);
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_onsite_repair_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_checklist_item_id INTEGER NOT NULL,
            severity TEXT,
            action_taken TEXT,
            repaired_by TEXT,
            repaired_at TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    // Open job numbers / checklist IDs downloaded from the Job Service Report the last time
    // the device was online; hand-typed numbers offline are compared against this list.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS open_job_numbers (
            job_number TEXT PRIMARY KEY,
            downloaded_at TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Reminders a manager sends to the reviewer a fault is waiting on.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_fault_reminders (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            fault_approval_id INTEGER NOT NULL,
            sent_by_user_id INTEGER NOT NULL,
            sent_by_name TEXT NOT NULL,
            sent_at TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Append-only audit trail of every reviewer action on a fault.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_fault_decision_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            fault_approval_id INTEGER NOT NULL,
            report_id INTEGER NOT NULL,
            action TEXT NOT NULL,
            from_severity TEXT NOT NULL,
            to_severity TEXT,
            reviewer TEXT NOT NULL,
            review_method TEXT NOT NULL,
            notes TEXT,
            recorded_by TEXT NOT NULL,
            is_provisional INTEGER NOT NULL DEFAULT 0,
            next_user_id INTEGER,
            logged_at TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Every change of an asset's Red/Yellow/Green tag, with who, when, why and which report
    // caused it (Manual 8.1 and 8.2: status and reason documented, records keep the user
    // name and timestamp). Rows are only ever added, never edited.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS asset_tag_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_id INTEGER NOT NULL,
            tag_status TEXT NOT NULL,
            previous_tag_status TEXT,
            reason TEXT,
            report_id INTEGER,
            changed_by TEXT,
            changed_at TEXT NOT NULL,
            FOREIGN KEY (asset_id) REFERENCES assets(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS maintenance_triggers (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            asset_id INTEGER NOT NULL,
            mr_level TEXT NOT NULL,
            trigger_type TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 0,
            interval_value INTEGER NOT NULL DEFAULT 0,
            warning_value INTEGER NOT NULL DEFAULT 0,
            running_value INTEGER NOT NULL DEFAULT 0,
            tally_value INTEGER NOT NULL DEFAULT 0,
            last_reset_date TEXT,
            FOREIGN KEY (asset_id) REFERENCES assets(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: add last_reset_date to maintenance_triggers for databases created before
    // the CA (Calendar days) trigger existed. Unlike the other trigger types, CA accrues
    // from elapsed real time rather than from report deltas, so it needs a reference date
    // to measure "days since" against -- this is that reference. Backfilled to today for
    // existing rows/databases since there's no historical reset date to recover; every
    // asset's CA clock effectively (re)starts counting from the moment of this upgrade.
    // Mirrors the mri_fault_approvals migration pattern above (PRAGMA table_info check +
    // ALTER TABLE), and is kept current via sync_ca_triggers / reset_trigger_running_values.
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(maintenance_triggers)")
            .map_err(|e| e.to_string())?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        if !cols.iter().any(|c| c == "last_reset_date") {
            conn.execute(
                "ALTER TABLE maintenance_triggers ADD COLUMN last_reset_date TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE maintenance_triggers SET last_reset_date = date('now') WHERE last_reset_date IS NULL",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    conn.execute(
        "CREATE TABLE IF NOT EXISTS checklist_sections (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS app_users (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            email TEXT NOT NULL UNIQUE,
            role TEXT NOT NULL,
            active INTEGER NOT NULL DEFAULT 1,
            created_date TEXT NOT NULL,
            updated_date TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS permissions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            code TEXT NOT NULL UNIQUE,
            label TEXT NOT NULL,
            category TEXT NOT NULL
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS role_permissions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            role TEXT NOT NULL,
            permission_code TEXT NOT NULL,
            UNIQUE(role, permission_code)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS user_permission_overrides (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            permission_code TEXT NOT NULL,
            granted INTEGER NOT NULL,
            UNIQUE(user_id, permission_code),
            FOREIGN KEY (user_id) REFERENCES app_users(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Per-user country scoping. Zero rows for a user = unrestricted (sees every country) --
    // this is deliberate so shipping this feature never locks anyone out until an admin
    // actually assigns countries to them. Operator/Job Supervisor are limited to exactly one
    // row by set_user_country_access; Maintenance Supervisor/Maintenance Manager-FSM may have
    // several; Administrator is always unrestricted regardless of any rows here.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS user_country_access (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            country TEXT NOT NULL,
            UNIQUE(user_id, country),
            FOREIGN KEY (user_id) REFERENCES app_users(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    seed_permissions(&conn)?;
    seed_regional_role(&conn)?;

    // One-time rename migration: existing installs still have app_users/role_permissions
    // rows keyed to the old tier names. These three are unambiguous 1-to-1 renames and can
    // be applied automatically; "Tier 1" is deliberately left alone here since it now maps
    // to two different new roles (Operator / Job Supervisor) and needs a human decision per
    // user, made through the Administration screen once it offers the new role names.
    for (old_role, new_role) in [
        ("View Only", "Data Miner View"),
        ("Tier 2", "Maintenance Supervisor"),
        ("Tier 3", "Maintenance Manager / FSM"),
    ] {
        conn.execute(
            "UPDATE app_users SET role = ?1 WHERE role = ?2",
            rusqlite::params![new_role, old_role],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE role_permissions SET role = ?1 WHERE role = ?2",
            rusqlite::params![new_role, old_role],
        )
        .map_err(|e| e.to_string())?;
    }

    conn.execute(
        "CREATE TABLE IF NOT EXISTS lookups (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            criteria TEXT NOT NULL,
            name TEXT NOT NULL,
            active INTEGER NOT NULL DEFAULT 1,
            UNIQUE(criteria, name)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS checklist_databank (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            code TEXT NOT NULL UNIQUE,
            description TEXT NOT NULL,
            level TEXT NOT NULL DEFAULT 'MR-I',
            active INTEGER NOT NULL DEFAULT 1
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS header_field_catalog (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL UNIQUE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mid_field_catalog (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL UNIQUE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS footer_field_catalog (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL UNIQUE
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    seed_field_catalogs(&conn)?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_templates (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_name TEXT NOT NULL,
            asset_type_id INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'Draft',
            created_by TEXT NOT NULL DEFAULT 'local user',
            created_date TEXT NOT NULL,
            updated_by TEXT NOT NULL DEFAULT 'local user',
            updated_date TEXT NOT NULL,
            FOREIGN KEY (asset_type_id) REFERENCES asset_types(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_header_fields (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            header_field_id INTEGER NOT NULL,
            label_override TEXT,
            data_type TEXT NOT NULL DEFAULT 'text',
            required INTEGER NOT NULL DEFAULT 0,
            display_order INTEGER NOT NULL DEFAULT 0,
            default_value TEXT,
            FOREIGN KEY (template_id) REFERENCES mri_templates(id),
            FOREIGN KEY (header_field_id) REFERENCES header_field_catalog(id),
            UNIQUE(template_id, header_field_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_checklist_items (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        template_id INTEGER NOT NULL,
        checklist_item_id INTEGER NOT NULL,
        section_id INTEGER,
        severity TEXT,
        display_order INTEGER NOT NULL DEFAULT 0,
        required INTEGER NOT NULL DEFAULT 0,
        FOREIGN KEY (template_id) REFERENCES mri_templates(id),
        FOREIGN KEY (checklist_item_id) REFERENCES checklist_databank(id),
        FOREIGN KEY (section_id) REFERENCES checklist_sections(id),
        UNIQUE(template_id, checklist_item_id)
    )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_mid_fields (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            mid_field_id INTEGER NOT NULL,
            display_order INTEGER NOT NULL DEFAULT 0,
            FOREIGN KEY (template_id) REFERENCES mri_templates(id),
            FOREIGN KEY (mid_field_id) REFERENCES mid_field_catalog(id),
            UNIQUE(template_id, mid_field_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_footer_fields (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            footer_field_id INTEGER NOT NULL,
            display_order INTEGER NOT NULL DEFAULT 0,
            FOREIGN KEY (template_id) REFERENCES mri_templates(id),
            FOREIGN KEY (footer_field_id) REFERENCES footer_field_catalog(id),
            UNIQUE(template_id, footer_field_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // One equipment drawing per template. image_data holds the uploaded picture as a
    // data: URL (same base64-in-SQLite approach already used for asset type icons), which
    // keeps everything inside the single encrypted SQLite file with no separate file storage
    // to manage offline.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_drawings (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL UNIQUE,
            image_data TEXT NOT NULL,
            updated_date TEXT NOT NULL,
            FOREIGN KEY (template_id) REFERENCES mri_templates(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // A clickable point on the drawing. x/y are stored as fractions (0.0-1.0) of the
    // image's width/height rather than pixels, so the same hotspot still lines up correctly
    // no matter what size the image is rendered at.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_drawing_hotspots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            x REAL NOT NULL,
            y REAL NOT NULL,
            label TEXT,
            display_order INTEGER NOT NULL DEFAULT 0,
            FOREIGN KEY (template_id) REFERENCES mri_templates(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Many-to-many: a hotspot can represent more than one checklist item (e.g. a cluster of
    // bolts), and the same checklist item can be pinned at more than one spot on the drawing.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS template_drawing_hotspot_items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            hotspot_id INTEGER NOT NULL,
            template_checklist_item_id INTEGER NOT NULL,
            FOREIGN KEY (hotspot_id) REFERENCES template_drawing_hotspots(id),
            FOREIGN KEY (template_checklist_item_id) REFERENCES template_checklist_items(id),
            UNIQUE(hotspot_id, template_checklist_item_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_reports (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            asset_id INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'Draft',
            submitted_by TEXT,
            submitted_date TEXT,
            approved_by TEXT,
            approved_date TEXT,
            created_date TEXT NOT NULL,
            FOREIGN KEY (template_id) REFERENCES mri_templates(id),
            FOREIGN KEY (asset_id) REFERENCES assets(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_header_values (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_header_field_id INTEGER NOT NULL,
            value TEXT,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_header_field_id) REFERENCES template_header_fields(id),
            UNIQUE(report_id, template_header_field_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_checklist_results (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_checklist_item_id INTEGER NOT NULL,
            status TEXT,
            severity TEXT,
            issue_details TEXT,
            action_taken TEXT,
            date_observed TEXT,
            closure_status TEXT NOT NULL DEFAULT 'Pending',
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_checklist_item_id) REFERENCES template_checklist_items(id),
            UNIQUE(report_id, template_checklist_item_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: add reported_by/reported_at to mri_report_checklist_results for databases
    // created before this existed. These capture WHO first flagged an issue and WHEN --
    // separate from date_observed (a plain text field the operator types in) and separate
    // from mri_fault_approvals' reviewer/created_date (that's the supervisor's review
    // action, not the original entry). Stamped once, the first time an item is saved as
    // Fail, and never overwritten by a later edit to action_taken/closure_status -- see
    // set_mri_report_checklist_result. This is what lets the PDF show a recurring finding's
    // full history (one stamped entry per MR-I cycle it reappeared on) instead of only the
    // current report's text. Mirrors the mri_fault_approvals migration pattern above
    // (PRAGMA table_info check + ALTER TABLE).
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(mri_report_checklist_results)")
            .map_err(|e| e.to_string())?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        if !cols.iter().any(|c| c == "reported_by") {
            conn.execute(
                "ALTER TABLE mri_report_checklist_results ADD COLUMN reported_by TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "reported_at") {
            conn.execute(
                "ALTER TABLE mri_report_checklist_results ADD COLUMN reported_at TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    // Append-only log of follow-up actions on a checklist item, layered on top of the
    // original issue_details/action_taken/reported_by/reported_at captured in
    // mri_report_checklist_results (which stays exactly as-is -- this table never
    // touches it). Each row is a permanent, stamped entry: who wrote it and exactly
    // when. Rows are never edited or deleted, only added -- e.g. a Job/Maintenance
    // Supervisor closing a pending Minor item writes one entry here with their note;
    // if the same issue reappears on a later report, that report gets its own rows.
    // Combined with the cross-report matching in get_mri_checklist_history (via
    // template_checklist_items.checklist_item_id), this lets the PDF's recurring-
    // finding thread show the full chain of actions from when an issue was first
    // raised to when it was finally closed, across every MR-I cycle it carried
    // through, without anyone needing to open the older reports.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_checklist_action_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_checklist_item_id INTEGER NOT NULL,
            action_text TEXT NOT NULL,
            recorded_by TEXT,
            recorded_at TEXT NOT NULL,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_checklist_item_id) REFERENCES template_checklist_items(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_mid_values (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_mid_field_id INTEGER NOT NULL,
            value TEXT,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_mid_field_id) REFERENCES template_mid_fields(id),
            UNIQUE(report_id, template_mid_field_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    {
        let mut has_route_points = false;
        let mut stmt = conn
            .prepare("PRAGMA table_info(mri_report_mid_values)")
            .map_err(|e| e.to_string())?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        if cols.iter().any(|c| c == "route_points") {
            has_route_points = true;
        }
        if !has_route_points {
            conn.execute(
                "ALTER TABLE mri_report_mid_values ADD COLUMN route_points TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_footer_values (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_footer_field_id INTEGER NOT NULL,
            value TEXT,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_footer_field_id) REFERENCES template_footer_fields(id),
            UNIQUE(report_id, template_footer_field_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Supporting photos/files attached to one checklist item's result on one report.
    // Several can be attached to the same item (a gallery), so this is not UNIQUE per item.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_attachments (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_checklist_item_id INTEGER NOT NULL,
            file_name TEXT NOT NULL,
            file_type TEXT NOT NULL,
            data TEXT NOT NULL,
            uploaded_date TEXT NOT NULL,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_checklist_item_id) REFERENCES template_checklist_items(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Tracks the reviewer approval/reclassification workflow for a single Fail'd
    // checklist result on a report — one row per (report_id, template_checklist_item_id).
    // Created automatically (Pending) the first time a Moderate or Critical severity is
    // set on a Fail. decision moves Pending -> Approved | Reclassified | Rejected.
    // review_method distinguishes an in-person approval from one taken over the phone
    // while offline, per the Faults Severity Classification doc's offline approval flow.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_fault_approvals (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            template_checklist_item_id INTEGER NOT NULL,
            original_severity TEXT NOT NULL,
            decision TEXT NOT NULL DEFAULT 'Pending',
            new_severity TEXT,
            reviewer TEXT,
            review_method TEXT,
            notes TEXT,
            created_date TEXT NOT NULL,
            updated_date TEXT NOT NULL,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id),
            FOREIGN KEY (template_checklist_item_id) REFERENCES template_checklist_items(id),
            UNIQUE(report_id, template_checklist_item_id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Migration: add the offline/provisional-approval and carryforward columns to
    // mri_fault_approvals for databases created before this feature existed. Mirrors
    // the route_points migration pattern above (PRAGMA table_info check + ALTER TABLE).
    // recorded_by: who actually entered the decision (may be a Job Supervisor phoning
    //   it in on the real authority's behalf, distinct from `reviewer`).
    // provisional_status: 'Provisional' | 'Confirmed' | NULL (NULL = decision was made
    //   directly by the authority themselves, so confirmation doesn't apply).
    // confirmed_by / confirmed_date: set when the real authority later confirms a
    //   Provisional entry. Per the offline design, the decision takes effect
    //   immediately when recorded — confirmation only formalizes the paper trail.
    // carried_to_report_id: links a Carryforward decision to the MR-I report it
    //   reappears on in a later cycle.
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(mri_fault_approvals)")
            .map_err(|e| e.to_string())?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        if !cols.iter().any(|c| c == "recorded_by") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN recorded_by TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "provisional_status") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN provisional_status TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "confirmed_by") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN confirmed_by TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "confirmed_date") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN confirmed_date TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "carried_to_report_id") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN carried_to_report_id INTEGER",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        // acknowledged_by / acknowledged_date: per the Faults Severity Classification doc,
        // a Moderate fault's reviewed outcome (Approved/Reclassified/Rejected) requires the
        // respective Maintenance Manager or FSM to be informed. These stay NULL until an
        // mri.acknowledge_critical holder explicitly acknowledges it -- see
        // get_mri_fault_decisions_pending_acknowledgment / acknowledge_mri_fault_decision.
        if !cols.iter().any(|c| c == "acknowledged_by") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN acknowledged_by TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "acknowledged_date") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN acknowledged_date TEXT",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        // Named routing: per the user's requirement, a "needs your attention" item should
        // only light up for the specific person it was escalated to, not broadcast to
        // everyone holding the role. assigned_to_user_id carries the current reviewer
        // target (set at endorsement, and re-set if a Moderate fault is escalated up to
        // Critical). acknowledgment_assigned_to_user_id is the separate named target for
        // the "Maintenance Manager/FSM shall be informed" step, chosen when the Moderate
        // decision is finalized. Both nullable -- NULL means not yet assigned.
        if !cols.iter().any(|c| c == "assigned_to_user_id") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN assigned_to_user_id INTEGER",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        if !cols.iter().any(|c| c == "acknowledgment_assigned_to_user_id") {
            conn.execute(
                "ALTER TABLE mri_fault_approvals ADD COLUMN acknowledgment_assigned_to_user_id INTEGER",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    // Tracks the repair/rectification loop for a fault that closed Red-Tagged (i.e. a
    // Critical fault that was NOT reclassified down). One row per fault_approval_id —
    // created once the review decision leaves the equipment Red-Tagged. tag_status starts
    // 'Red' and flips to 'Green' once repair is verified, per Diagram A's Sr. Technician/
    // Supervisor rectification loop (technician assigned -> parts availability -> repair
    // -> verification -> tag removed).
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_fault_rectifications (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            fault_approval_id INTEGER NOT NULL UNIQUE,
            assigned_technician TEXT,
            parts_status TEXT NOT NULL DEFAULT 'Awaiting',
            repair_date TEXT,
            verified_by TEXT,
            verified_date TEXT,
            tag_status TEXT NOT NULL DEFAULT 'Red',
            created_date TEXT NOT NULL,
            updated_date TEXT NOT NULL,
            FOREIGN KEY (fault_approval_id) REFERENCES mri_fault_approvals(id)
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    // Figure 4: a repair is verified only after a function test; kept on the rectification.
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN function_test_passed INTEGER", []);
    // Figure 4: the field team is told about equipment limitations while a fault is open.
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN limitations_note TEXT", []);
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN limitations_informed_by TEXT", []);
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN limitations_informed_date TEXT", []);
    // Which part the repair is waiting for (free text, e.g. "Pump seal kit"), so repairs
    // waiting for parts can be grouped by part for logistics.
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN awaited_part TEXT", []);
    // FB-022: what was done to fix the fault, written by the person who closes it.
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN action_taken TEXT", []);
    // FB-024: "Other faults" -- checklist items that belong to one report only.
    let _ = conn.execute("ALTER TABLE template_checklist_items ADD COLUMN adhoc_report_id INTEGER", []);
    // FB-018: unit variant templates, and the variant a unit uses (NULL = its kind's standard template).
    let _ = conn.execute("ALTER TABLE mri_templates ADD COLUMN is_variant INTEGER NOT NULL DEFAULT 0", []);
    let _ = conn.execute("ALTER TABLE assets ADD COLUMN mri_template_id INTEGER", []);
    // TPL-2 (MR-I template approval, 24 Nov 2026): Draft -> Submitted -> Endorsed -> Approved.
    // A change to an approved template is made as a new version (revision_of); when that is
    // approved the old version is set Not in use and points at it (superseded_by).
    let _ = conn.execute("ALTER TABLE mri_templates ADD COLUMN approval TEXT NOT NULL DEFAULT 'Draft'", []);
    let _ = conn.execute("ALTER TABLE mri_templates ADD COLUMN version INTEGER NOT NULL DEFAULT 1", []);
    let _ = conn.execute("ALTER TABLE mri_templates ADD COLUMN revision_of INTEGER", []);
    let _ = conn.execute("ALTER TABLE mri_templates ADD COLUMN superseded_by INTEGER", []);
    conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_template_approval_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            template_id INTEGER NOT NULL,
            action TEXT NOT NULL,
            by_user_id INTEGER,
            by_name TEXT,
            at TEXT NOT NULL,
            note TEXT
        )",
        [],
    )
    .map_err(|e| e.to_string())?;
    template_approval_upgrade(&conn)?;
    let _ = conn.execute("ALTER TABLE checklist_databank ADD COLUMN adhoc INTEGER NOT NULL DEFAULT 0", []);
    // FB-013: who the reviewer assigned to rectify the fault, and whether they have seen it.
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN assigned_technician_user_id INTEGER", []);
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN assigned_at TEXT", []);
    let _ = conn.execute("ALTER TABLE mri_fault_rectifications ADD COLUMN assignee_seen_at TEXT", []);
    // FB-026: one row per deleted MR-I report, with the MOC that authorised it.
    let _ = conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_deletion_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            asset_code TEXT,
            report_status TEXT,
            submitted_by TEXT,
            submitted_date TEXT,
            deleted_by TEXT NOT NULL,
            moc_reference TEXT NOT NULL,
            moc_approved_by TEXT NOT NULL,
            method TEXT NOT NULL,
            deleted_at TEXT NOT NULL
        )",
        [],
    );
    // FB-006: audit trail of changes made to an MR-I report after it was submitted.
    let _ = conn.execute(
        "CREATE TABLE IF NOT EXISTS mri_report_edit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            report_id INTEGER NOT NULL,
            part TEXT NOT NULL,
            item_label TEXT NOT NULL,
            field TEXT NOT NULL,
            old_value TEXT,
            new_value TEXT,
            changed_by TEXT,
            changed_at TEXT NOT NULL,
            seen_by_submitter_at TEXT,
            FOREIGN KEY (report_id) REFERENCES mri_reports(id)
        )",
        [],
    );
    // Email notifications (Part 1): outbox of emails waiting to be sent through tenant 2.
    // A workflow action inserts one row as its last write; a background worker sends
    // Queued rows when online. dedupe_key is UNIQUE so the same event never queues twice.
    // Addresses are stored as JSON arrays. would_have_gone_to keeps the real recipients
    // when Mail mode is Redirect or the email is a simulated test. No secrets or tokens.
    let _ = conn.execute(
        "CREATE TABLE IF NOT EXISTS email_outbox (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            dedupe_key TEXT NOT NULL UNIQUE,
            event TEXT NOT NULL,
            record_type TEXT,
            record_id TEXT,
            to_addresses TEXT NOT NULL DEFAULT '[]',
            cc_addresses TEXT NOT NULL DEFAULT '[]',
            bcc_addresses TEXT NOT NULL DEFAULT '[]',
            would_have_gone_to TEXT,
            subject TEXT NOT NULL,
            body TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'Queued',
            mail_mode TEXT NOT NULL DEFAULT 'Redirect',
            is_test INTEGER NOT NULL DEFAULT 0,
            attempts INTEGER NOT NULL DEFAULT 0,
            next_attempt_at TEXT,
            last_error TEXT,
            created_by_user_id INTEGER,
            created_at TEXT NOT NULL,
            sent_at TEXT
        )",
        [],
    );
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_email_outbox_status ON email_outbox(status, next_attempt_at)",
        [],
    );
    // Email sender settings (tenant 2 IDs, sender address, when the secret was saved).
    // The client secret itself is never stored here; it lives in Windows Credential Manager.
    let _ = conn.execute(
        "CREATE TABLE IF NOT EXISTS email_settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            updated_by_user_id INTEGER
        )",
        [],
    );
    // Every Mail mode or pilot list change: who, when, from what to what (step 27).
    let _ = conn.execute(
        "CREATE TABLE IF NOT EXISTS email_mode_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            changed_at TEXT NOT NULL,
            changed_by_user_id INTEGER,
            old_mode TEXT,
            new_mode TEXT NOT NULL,
            pilot_list TEXT
        )",
        [],
    );

    // One-time (but safe to run every startup) cleanup: earlier versions of
    // purge_mri_reports deleted reports without also clearing their Fault Review data,
    // leaving orphaned rows that kept showing up in the Pending Approvals / Awaiting
    // Confirmation / Rectification Queue drawer after a purge. This removes any fault
    // approval (and its rectification, if any) whose report no longer exists. Naturally
    // idempotent -- a no-op once there's nothing orphaned left to clean.
    conn.execute(
        "DELETE FROM mri_fault_rectifications
         WHERE fault_approval_id IN (
             SELECT id FROM mri_fault_approvals
             WHERE report_id NOT IN (SELECT id FROM mri_reports)
         )",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_fault_approvals WHERE report_id NOT IN (SELECT id FROM mri_reports)",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Figure 3: the operations supervisor inserts the cost to perform the MR on the report.
    // Manual 8.2: every record keeps the name of the responsible user and a timestamp, so
    // attachments and the header/mid/footer answers are stamped too. The error from an
    // already-present column is deliberately ignored (same pattern as the migrations above).
    for stmt in [
        "ALTER TABLE mri_reports ADD COLUMN mr_cost REAL",
        "ALTER TABLE mri_reports ADD COLUMN component_id INTEGER",
        "ALTER TABLE mri_reports ADD COLUMN mr_cost_by TEXT",
        "ALTER TABLE mri_reports ADD COLUMN mr_cost_date TEXT",
        "ALTER TABLE mri_report_attachments ADD COLUMN uploaded_by TEXT",
        "ALTER TABLE mri_report_header_values ADD COLUMN updated_by TEXT",
        "ALTER TABLE mri_report_header_values ADD COLUMN updated_at TEXT",
        "ALTER TABLE mri_report_mid_values ADD COLUMN updated_by TEXT",
        "ALTER TABLE mri_report_mid_values ADD COLUMN updated_at TEXT",
        "ALTER TABLE mri_report_footer_values ADD COLUMN updated_by TEXT",
        "ALTER TABLE mri_report_footer_values ADD COLUMN updated_at TEXT",
    ] {
        let _ = conn.execute(stmt, []);
    }
    grant_administrator_everything(&conn)?;

    Ok(conn)
}

// Every command handler calls get_connection() -- previously that meant opening a brand
// new SQLite connection, re-deriving the SQLCipher key (a deliberately slow operation),
// and re-running the entire schema migration above on EVERY single call. That overhead
// piling up across several commands firing at once (e.g. the Footer step's four queries
// on mount) was almost certainly what caused reported app hangs. Now the connection is
// opened and migrated once, cached here, and reused (behind a Mutex, since rusqlite's
// Connection isn't safely shared across threads without one) for the rest of the app's
// run. Every existing `let conn = get_connection()?;` call site keeps working unchanged,
// since MutexGuard<Connection> transparently derefs to Connection.
//
// IMPORTANT: because std::sync::Mutex is not reentrant, no function holding a `conn` from
// this may call another function that itself calls get_connection() again -- that would
// deadlock. Always pass the existing `&conn` down to helpers instead (as the codebase
// already does almost everywhere -- see the delete_mri_template fix that removed the one
// exception to this).
static DB_CONNECTION: OnceLock<Mutex<Connection>> = OnceLock::new();

fn get_connection() -> Result<MutexGuard<'static, Connection>, String> {
    if DB_CONNECTION.get().is_none() {
        let conn = open_and_migrate_connection()?;
        // If another thread's call raced us here and won, just drop our extra connection --
        // whichever one gets stored is the one every future call will share.
        let _ = DB_CONNECTION.set(Mutex::new(conn));
    }
    DB_CONNECTION
        .get()
        .expect("DB connection was just initialized above")
        .lock()
        .map_err(|_| "Database connection lock was poisoned by an earlier error".to_string())
}

// One on/off switch per dashboard item, shown under "Dashboards" in Administration > Roles and
// Users > Permissions. The first time this runs, every existing role gets all of them, so
// nobody loses a dashboard they can see today; after that the Administrator decides.
const DASHBOARD_PERMS: [(&str, &str); 22] = [
    ("dashboard.view", "Open the Dashboard area"),
    ("dash.overview", "Overview"),
    ("dash.history", "Asset MR-I History"),
    ("dash.1", "1 · Fleet Status by Tag Colour"),
    ("dash.2", "2 · Open Faults by Severity"),
    ("dash.3", "3 · Fault Aging"),
    ("dash.4", "4 · Fault Closure Rate"),
    ("dash.5", "5 · Decisions Waiting, by Reviewer"),
    ("dash.6", "6 · Review Turnaround"),
    ("dash.7", "7 · Repair Queue and Repair Time"),
    ("dash.8", "8 · Time Spent Red or Yellow"),
    ("dash.9", "9 · Repeat Faults"),
    ("dash.10", "10 · Phone Decisions and Acknowledgements"),
    ("dash.11", "11 · MR-I Reports per Period"),
    ("dash.12", "12 · Red Units Under Exemption (MOC)"),
    ("dash.13", "13 · MR-II Due Forecast"),
    ("dash.14", "14 · Inspectors"),
    ("dash.15", "15 · Supervisors"),
    ("dash.16", "16 · Reviewers"),
    ("dash.17", "17 · Technicians"),
    ("dash.18", "18 · Managers and FSM"),
    ("dash.19", "19 · Fault Trends by Equipment"),
];

// Dashboards 20-28 (MR-I reports list, 23 Nov 2026). Unlike 1-19 they are not given to every
// role: once, each goes to the roles of the user tier it was planned for, plus Administrator
// and Data Miner View. The Administrator can change this afterwards in Roles.
const TIER2_DASH_ROLES: [&str; 6] = ["Job Supervisor", "Operations Coordinator", "Maintenance Supervisor", "Maintenance Manager / FSM", "Administrator", "Data Miner View"];
const TIER3_DASH_ROLES: [&str; 3] = ["Maintenance Manager / FSM", "Administrator", "Data Miner View"];
// (code, label, Tier 3 only)
const NEW_DASHBOARD_PERMS: [(&str, &str, bool); 9] = [
    ("dash.20", "20 · Inspection Sequence per Job", false),
    ("dash.21", "21 · On-site Repairs Log", false),
    ("dash.22", "22 · Sign-off Completeness", false),
    ("dash.23", "23 · Data Quality", false),
    ("dash.24", "24 · Usage per Job", false),
    ("dash.25", "25 · MR Cost", true),
    ("dash.26", "26 · Critical Fault Audit Trail", true),
    ("dash.27", "27 · Faults by Client", true),
    ("dash.28", "28 · Exemption (MOC) Audit", true),
];

fn seed_dashboard_permissions(conn: &Connection) -> Result<(), String> {
    for (code, label, _) in NEW_DASHBOARD_PERMS.iter() {
        conn.execute(
            "INSERT INTO permissions (code, label, category) VALUES (?1, ?2, 'Dashboards')
             ON CONFLICT(code) DO UPDATE SET label = excluded.label",
            rusqlite::params![code, label],
        )
        .map_err(|e| e.to_string())?;
    }
    for (code, label) in DASHBOARD_PERMS.iter() {
        conn.execute(
            "INSERT INTO permissions (code, label, category) VALUES (?1, ?2, 'Dashboards')
             ON CONFLICT(code) DO UPDATE SET label = excluded.label",
            rusqlite::params![code, label],
        )
        .map_err(|e| e.to_string())?;
    }
    conn.execute("CREATE TABLE IF NOT EXISTS app_migrations (name TEXT PRIMARY KEY)", [])
        .map_err(|e| e.to_string())?;
    // Dashboard 19 (Fault trends by equipment, added 20 Nov 2026): once, give it to every role
    // that can already open Dashboard 9 (Repeat faults), so nobody has to switch it on by hand.
    let done19: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM app_migrations WHERE name = 'dashboard_permission_19'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if done19 == 0 {
        conn.execute(
            "INSERT OR IGNORE INTO role_permissions (role, permission_code) SELECT role, 'dash.19' FROM role_permissions WHERE permission_code = 'dash.9'",
            [],
        )
        .map_err(|e| e.to_string())?;
        conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('dashboard_permission_19')", [])
            .map_err(|e| e.to_string())?;
    }
    // Dashboards 20-28: once, switch each on for the roles of its tier.
    let done20: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM app_migrations WHERE name = 'dashboard_permissions_20_28'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if done20 == 0 {
        for (code, _, tier3_only) in NEW_DASHBOARD_PERMS.iter() {
            let roles: &[&str] = if *tier3_only { &TIER3_DASH_ROLES } else { &TIER2_DASH_ROLES };
            for role in roles {
                conn.execute(
                    "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, ?2)",
                    rusqlite::params![role, code],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('dashboard_permissions_20_28')", [])
            .map_err(|e| e.to_string())?;
    }
    // CL4-4 (Clarification 4, 24 Nov 2026): the Operations Coordinator is Tier 2, so once give it
    // the Tier 2 dashboards 20-24 on installs that were set up before it was in TIER2_DASH_ROLES.
    let done_oc: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM app_migrations WHERE name = 'dashboard_permissions_20_24_ops_coordinator'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if done_oc == 0 {
        for (code, _, tier3_only) in NEW_DASHBOARD_PERMS.iter() {
            if *tier3_only {
                continue;
            }
            conn.execute(
                "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES ('Operations Coordinator', ?1)",
                [code],
            )
            .map_err(|e| e.to_string())?;
        }
        conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('dashboard_permissions_20_24_ops_coordinator')", [])
            .map_err(|e| e.to_string())?;
    }
    let done: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM app_migrations WHERE name = 'dashboard_permissions'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if done > 0 {
        return Ok(());
    }
    let roles: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT DISTINCT role FROM role_permissions UNION SELECT DISTINCT role FROM app_users")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.filter_map(|r| r.ok()).collect()
    };
    for role in roles.iter() {
        for (code, _) in DASHBOARD_PERMS.iter() {
            conn.execute(
                "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, ?2)",
                rusqlite::params![role, code],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('dashboard_permissions')", [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

// TPL-1 (MR-I template approval, 24 Nov 2026): the Regional Maintenance Manager / Regional
// Service Delivery Manager is a tier above the FSM. Once, it gets every permission the
// Maintenance Manager / FSM has (role defaults and dashboards, so fresh and existing installs
// match) plus "Approve MR-I templates". Afterwards the Administrator manages it in Roles.
pub const REGIONAL_ROLE: &str = "Regional Maintenance Manager / RSDM";
fn seed_regional_role(conn: &Connection) -> Result<(), String> {
    conn.execute("CREATE TABLE IF NOT EXISTS app_migrations (name TEXT PRIMARY KEY)", [])
        .map_err(|e| e.to_string())?;
    let done: i64 = conn
        .query_row("SELECT COUNT(*) FROM app_migrations WHERE name = 'role_regional_manager'", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if done > 0 {
        return Ok(());
    }
    conn.execute(
        "INSERT OR IGNORE INTO role_permissions (role, permission_code)
         SELECT ?1, permission_code FROM role_permissions WHERE role = 'Maintenance Manager / FSM'",
        [REGIONAL_ROLE],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, 'mri_templates.approve')",
        [REGIONAL_ROLE],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('role_regional_manager')", [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn seed_permissions(conn: &Connection) -> Result<(), String> {
    let perms: [(&str, &str, &str); 28] = [
        ("assets.view", "View assets", "Asset Registry"),
        ("assets.create", "Create assets", "Asset Registry"),
        ("assets.edit", "Edit assets", "Asset Registry"),
        ("assets.delete", "Delete assets", "Asset Registry"),
        (
            "triggers.edit",
            "Edit maintenance triggers",
            "Asset Registry",
        ),
        ("mri.submit", "Submit MR-I reports", "MR-I Reporting"),
        (
            "mri.edit_after_submit",
            "Edit MR-I after submission",
            "MR-I Reporting",
        ),
        ("mri.close_defect", "Close MR-I faults", "MR-I Reporting"),
        ("mri.approve", "Approve MR-I reports", "MR-I Reporting"),
        (
            "mri.endorse_report",
            "Endorse a submitted MR-I report -- closes it if Minor-only, or escalates its Moderate/Critical faults for review",
            "MR-I Reporting",
        ),
        (
            "mri.acknowledge_critical",
            "Acknowledge Moderate fault reviews (FSM/Maintenance Manager informed, per the severity doc)",
            "MR-I Reporting",
        ),
        (
            "mri.rectify",
            "Perform fault rectification (technician assignment, repair, tag removal)",
            "MR-I Reporting",
        ),
        (
            "mri.confirm_provisional",
            "Confirm a phoned-in provisional approval decision",
            "MR-I Reporting",
        ),
        (
            "mri.record_provisional",
            "Relay and record a phoned-in decision on another authority's behalf",
            "MR-I Reporting",
        ),
        (
            "mri.enter_cost",
            "Enter the cost to perform the MR on a report (Figure 3, operations supervisor)",
            "MR-I Reporting",
        ),
        (
            "mri_templates.view",
            "View MR-I templates",
            "Administration",
        ),
        (
            "mri_templates.edit",
            "Create/edit MR-I templates",
            "Administration",
        ),
        (
            "mri_templates.delete",
            "Delete MR-I templates",
            "Administration",
        ),
        (
            "mri_templates.endorse",
            "Endorse or reject MR-I templates (Maintenance Manager / FSM)",
            "Administration",
        ),
        (
            "mri_templates.approve",
            "Approve MR-I templates (Regional Maintenance Manager)",
            "Administration",
        ),
        (
            "references.edit",
            "Edit reference data (asset types, checklist bank, lookups)",
            "Administration",
        ),
        ("data_browser.view", "View Data Browser", "Administration"),
        (
            "data_browser.edit",
            "Edit rows in Data Browser",
            "Administration",
        ),
        (
            "data_purging.execute",
            "Execute data purging",
            "Administration",
        ),
        ("backups.export", "Export backups", "Administration"),
        ("backups.import", "Import backups", "Administration"),
        (
            "admin.users.manage",
            "Manage users and permissions",
            "Administration",
        ),
        // Step 11 (A6): kept for manual "Send email" buttons later; no button uses it yet.
        (
            "email.send_manual",
            "Send emails from MMS (manual Send email buttons)",
            "Email",
        ),
    ];
    let email_perm_was_missing: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM permissions WHERE code = 'email.send_manual'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|e| e.to_string())?
        == 0;
    // Detect the very first run that adds the cost permission, so the new defaults below are
    // granted to existing installs exactly once (and never re-granted after an admin turns
    // them off).
    let cost_perm_was_missing: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM permissions WHERE code = 'mri.enter_cost'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|e| e.to_string())?
        == 0;
    for (code, label, category) in perms.iter() {
        conn.execute(
            "INSERT OR IGNORE INTO permissions (code, label, category) VALUES (?1, ?2, ?3)",
            rusqlite::params![code, label, category],
        )
        .map_err(|e| e.to_string())?;
    }
    // FB-029: "Fault" on screen. INSERT OR IGNORE keeps an existing label, so rename it here once.
    conn.execute(
        "UPDATE permissions SET label = 'Close MR-I faults' WHERE code = 'mri.close_defect' AND label = 'Close MR-I defects'",
        [],
    )
    .map_err(|e| e.to_string())?;

    // Only seed the baseline role -> permission defaults ONCE, the first time this
    // database is created. get_connection() calls seed_permissions() on every single
    // command invocation, so if we always re-inserted these defaults, any permission
    // an admin turned OFF in the Roles screen (e.g. "View assets" for View Only) would
    // silently come back the very next time any command ran. Checking that no role
    // has any permission recorded yet limits this to a true fresh install.
    let existing_role_perm_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM role_permissions", [], |row| {
            row.get(0)
        })
        .map_err(|e| e.to_string())?;

    if existing_role_perm_count > 0 {
        // One-time (flagged) alignment with the clarified tiers: the Administrator is an IT
        // role without review/approval authority, and the FSM can run the rectification step.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS app_migrations (name TEXT PRIMARY KEY)",
            [],
        )
        .map_err(|e| e.to_string())?;
        let already: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM app_migrations WHERE name = 'mri1_audit_permissions'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if already == 0 {
            conn.execute(
                "DELETE FROM role_permissions WHERE role = 'Administrator' AND permission_code IN
                 ('mri.edit_after_submit','mri.close_defect','mri.approve','mri.acknowledge_critical','mri.rectify',
                  'mri.confirm_provisional','mri.record_provisional','mri.endorse_report','mri.enter_cost')",
                [],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES ('Maintenance Manager / FSM', 'mri.rectify')",
                [],
            )
            .map_err(|e| e.to_string())?;
            conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('mri1_audit_permissions')", [])
                .map_err(|e| e.to_string())?;
        }
        if cost_perm_was_missing {
            // Existing install picking up this release: (1) the Operations Coordinator role
            // (Table 3 / Figure 1 review authority, alongside Maintenance Supervisor) starts
            // with the same permissions as Maintenance Supervisor; (2) the cost permission
            // goes to the operations/maintenance supervising roles (not Job Supervisor, whose
            // Manual 4.5 duties do not include costing); (3) Job Supervisor gets edit-after-submit, which
            // it already had in practice through the endorse right before that permission
            // was wired to the report lock.
            conn.execute(
                "INSERT OR IGNORE INTO role_permissions (role, permission_code)
                 SELECT 'Operations Coordinator', permission_code FROM role_permissions
                 WHERE role = 'Maintenance Supervisor'",
                [],
            )
            .map_err(|e| e.to_string())?;
            for role in [
                "Operations Coordinator",
                "Maintenance Supervisor",
                "Maintenance Manager / FSM",
            ] {
                conn.execute(
                    "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, 'mri.enter_cost')",
                    [role],
                )
                .map_err(|e| e.to_string())?;
            }
            conn.execute(
                "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES ('Job Supervisor', 'mri.edit_after_submit')",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        grant_email_permission_once(conn, email_perm_was_missing)?;
        seed_dashboard_permissions(conn)?;
        return Ok(());
    }

    let role_defaults: [(&str, &[&str]); 7] = [
        (
            "Data Miner View",
            &["assets.view", "mri_templates.view", "data_browser.view"],
        ),
        (
            "Operator",
            &[
                "assets.view",
                "mri.submit",
                "mri_templates.view",
                "data_browser.view",
            ],
        ),
        (
            "Job Supervisor",
            &[
                "assets.view",
                "mri.submit",
                "mri.edit_after_submit",
                "mri.record_provisional",
                "mri.endorse_report",
                "mri_templates.view",
                "data_browser.view",
            ],
        ),
        (
            "Operations Coordinator",
            &[
                "assets.view",
                "mri.submit",
                "mri.edit_after_submit",
                "mri.close_defect",
                "mri.confirm_provisional",
                "mri.rectify",
                "mri.endorse_report",
                "mri.enter_cost",
                "mri_templates.view",
                "data_browser.view",
            ],
        ),
        (
            "Maintenance Supervisor",
            &[
                "assets.view",
                "mri.submit",
                "mri.edit_after_submit",
                "mri.close_defect",
                "mri.confirm_provisional",
                "mri.rectify",
                "mri.endorse_report",
                "mri.enter_cost",
                "mri_templates.view",
                "data_browser.view",
            ],
        ),
        (
            "Maintenance Manager / FSM",
            &[
                "assets.view",
                "assets.create",
                "assets.edit",
                "assets.delete",
                "triggers.edit",
                "mri.submit",
                "mri.edit_after_submit",
                "mri.close_defect",
                "mri.approve",
                "mri.acknowledge_critical",
                "mri.rectify",
                "mri.confirm_provisional",
                "mri.endorse_report",
                "mri.enter_cost",
                "mri_templates.view",
                "mri_templates.edit",
                "data_browser.view",
            ],
        ),
        (
            "Administrator",
            &[
                "assets.view",
                "assets.create",
                "assets.edit",
                "assets.delete",
                "triggers.edit",
                "mri.submit",
                "mri_templates.view",
                "mri_templates.edit",
                "mri_templates.delete",
                "references.edit",
                "data_browser.view",
                "data_browser.edit",
                "data_purging.execute",
                "backups.export",
                "backups.import",
                "admin.users.manage",
            ],
        ),
    ];
    for (role, codes) in role_defaults.iter() {
        for code in codes.iter() {
            conn.execute(
                "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, ?2)",
                rusqlite::params![role, code],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    grant_email_permission_once(conn, email_perm_was_missing)?;
    seed_dashboard_permissions(conn)?;
    Ok(())
}

/// Step 11 (A6): give "Send emails from MMS" to its five roles once, the first time the
/// permission appears, so an Administrator can later turn it off without it coming back.
fn grant_email_permission_once(conn: &Connection, was_missing: bool) -> Result<(), String> {
    if !was_missing {
        return Ok(());
    }
    for role in ["Job Supervisor", "Operations Coordinator", "Maintenance Supervisor", "Maintenance Manager / FSM", REGIONAL_ROLE] {
        conn.execute(
            "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, 'email.send_manual')",
            [role],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn seed_field_catalogs(conn: &Connection) -> Result<(), String> {
    let header_fields = [
        "Country",
        "Service Line",
        "Asset No",
        "Client",
        "Location",
        "String No",
        "String OD",
        "Wall Thickness",
        "Reel Swivel Operating Hours",
        "Job Operating Hours",
        "Unit Model Capacity",
        "Previous Engine Hours",
        "Current Engine Hours",
        "Engine Hours (This Report)",
        "Type",
        "BOP Bore Size",
        "BOP Redressed for CT Size",
        "BOP Redressed for Slickline Wire Size",
        "IH Redress for CT Size",
        "Stuffing Box Redressed for Wire",
        "Stripper Redressed for CT Size",
        "Storage Capacity",
        "Tank Capacity",
        "MR II Due Date",
        "MR Initization Date",
        "Compliance Stage",
        "Maintenance Type",
        "Job Number",
        "Pre-Mobilization Checklist ID",
        "OEM Serial",
        "Max OD",
        "Top Connection",
        "Bottom Connection",
        "Previous RIF",
        "Current RIF",
    ];
    for label in header_fields.iter() {
        conn.execute(
            "INSERT OR IGNORE INTO header_field_catalog (label) VALUES (?1)",
            [label],
        )
        .map_err(|e| e.to_string())?;
    }

    let mid_fields = [
        "Distance Travelled Pre-Job (KM)",
        "Distance Travelled Post-Job (KM)",
    ];
    for label in mid_fields.iter() {
        conn.execute(
            "INSERT OR IGNORE INTO mid_field_catalog (label) VALUES (?1)",
            [label],
        )
        .map_err(|e| e.to_string())?;
    }

    let footer_fields = [
        "Remarks",
        "Cleaned",
        "Green Tagged",
        "Job Ready",
        "Pressure Tested",
        "Function Tested",
        "Operator",
        "Operator Date",
        "Supervisor",
        "Supervisor Date",
    ];
    for label in footer_fields.iter() {
        conn.execute(
            "INSERT OR IGNORE INTO footer_field_catalog (label) VALUES (?1)",
            [label],
        )
        .map_err(|e| e.to_string())?;
    }

    Ok(())
}

fn seed_triggers(conn: &Connection, asset_id: i64) -> Result<(), String> {
    for level in MR_LEVELS.iter() {
        for ttype in TRIGGER_TYPES.iter() {
            // last_reset_date seeds to today so a newly seeded CA trigger starts its
            // elapsed-days clock from creation time rather than from NULL (which
            // sync_ca_triggers treats as "never started" and skips).
            conn.execute(
                "INSERT INTO maintenance_triggers (asset_id, mr_level, trigger_type, last_reset_date) VALUES (?1, ?2, ?3, date('now'))",
                rusqlite::params![asset_id, level, ttype],
            ).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[tauri::command]
fn create_asset(asset: Asset) -> Result<String, String> {
    // FB-028: the kind of unit (asset type) is required; it decides which MR-I template applies.
    if asset.asset_type_id.is_none() {
        return Err("Choose the kind of unit before saving".to_string());
    }
    let conn = get_connection()?;
    check_unit_template(&conn, asset.asset_type_id, asset.mri_template_id)?;

    let existing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM assets WHERE asset_code = ?1",
            [&asset.asset_code],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if existing > 0 {
        return Err(format!("Asset code '{}' already exists", asset.asset_code));
    }

    conn.execute(
        "INSERT INTO assets (asset_code, asset_description, country, service_line, active, service_asset, vehicle, mr_last_action, last_action_by, last_action_dt, asset_type_id, client, mri_template_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        rusqlite::params![
            asset.asset_code, asset.asset_description, asset.country, asset.service_line,
            asset.active as i32, asset.service_asset as i32, asset.vehicle as i32,
            asset.mr_last_action, asset.last_action_by, asset.last_action_dt, asset.asset_type_id, asset.client,
            asset.mri_template_id
        ],
    ).map_err(|e| e.to_string())?;

    let asset_id = conn.last_insert_rowid();
    seed_triggers(&conn, asset_id)?;

    Ok("Asset created".to_string())
}

// viewer_user_id: when given, only assets in the countries that user may see are returned.
// The Maintenance Manager / FSM and the Administrator always see every asset; so do users
// with no country rows. Without viewer_user_id (admin data tools, dashboard, menu KPIs)
// every asset is returned, as before.
#[tauri::command]
fn get_assets(viewer_user_id: Option<i64>) -> Result<Vec<Asset>, String> {
    let conn = get_connection()?;
    let restriction = match viewer_user_id {
        Some(id) => {
            let role: String = conn
                .query_row("SELECT role FROM app_users WHERE id = ?1", [id], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            if role == "Maintenance Manager / FSM" || role == REGIONAL_ROLE {
                None
            } else {
                // Administrator and users without country rows -> None (see user_country_restriction).
                user_country_restriction(&conn, id)?
            }
        }
        None => None,
    };
    let mut stmt = conn.prepare("SELECT id, asset_code, asset_description, country, service_line, active, service_asset, vehicle, mr_last_action, last_action_by, last_action_dt, asset_type_id, client, tag_status, tag_reason, mri_template_id FROM assets")
        .map_err(|e| e.to_string())?;
    let assets = stmt
        .query_map([], |row| {
            Ok(Asset {
                id: row.get(0)?,
                asset_code: row.get(1)?,
                asset_description: row.get(2)?,
                country: row.get(3)?,
                service_line: row.get(4)?,
                active: row.get::<_, i32>(5)? != 0,
                service_asset: row.get::<_, i32>(6)? != 0,
                vehicle: row.get::<_, i32>(7)? != 0,
                mr_last_action: row.get(8)?,
                last_action_by: row.get(9)?,
                last_action_dt: row.get(10)?,
                asset_type_id: row.get(11)?,
                client: row.get(12)?,
                tag_status: row.get(13)?,
                tag_reason: row.get(14)?,
                mri_template_id: row.get(15)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(match restriction {
        None => assets,
        Some(allowed) => assets.into_iter().filter(|a| allowed.iter().any(|c| c == &a.country)).collect(),
    })
}

#[tauri::command]
fn update_asset(asset: Asset) -> Result<String, String> {
    let conn = get_connection()?;
    check_unit_template(&conn, asset.asset_type_id, asset.mri_template_id)?;
    conn.execute(
        "UPDATE assets SET asset_code=?1, asset_description=?2, country=?3, service_line=?4, active=?5, service_asset=?6, vehicle=?7, mr_last_action=?8, last_action_by=?9, last_action_dt=?10, asset_type_id=?11, client=?12, mri_template_id=?14 WHERE id=?13",
        rusqlite::params![
            asset.asset_code, asset.asset_description, asset.country, asset.service_line,
            asset.active as i32, asset.service_asset as i32, asset.vehicle as i32,
            asset.mr_last_action, asset.last_action_by, asset.last_action_dt, asset.asset_type_id, asset.client, asset.id,
            asset.mri_template_id
        ],
    ).map_err(|e| e.to_string())?;
    Ok("Asset updated".to_string())
}

// ---- Template components (positional sub-parts an MR-I template defines, e.g. Left / Right pump) ----

#[derive(Serialize, Deserialize)]
struct TemplateComponent {
    id: i64,
    template_id: i64,
    label: String,
    display_order: i64,
    active: bool,
}

fn read_template_components(conn: &rusqlite::Connection, template_id: Option<i64>) -> Result<Vec<TemplateComponent>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, template_id, label, display_order, active FROM template_components
             WHERE (?1 IS NULL OR template_id = ?1) ORDER BY template_id, display_order, id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([template_id], |row| {
            Ok(TemplateComponent {
                id: row.get(0)?,
                template_id: row.get(1)?,
                label: row.get(2)?,
                display_order: row.get(3)?,
                active: row.get::<_, i32>(4)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn get_template_components(template_id: i64) -> Result<Vec<TemplateComponent>, String> {
    let conn = get_connection()?;
    read_template_components(&conn, Some(template_id))
}

// Every component of every template, so list screens can show them without one query per template.
#[tauri::command]
fn get_all_template_components() -> Result<Vec<TemplateComponent>, String> {
    let conn = get_connection()?;
    read_template_components(&conn, None)
}

fn clean_component_label(label: &str) -> Result<String, String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("Component name is required".to_string());
    }
    if trimmed.chars().count() > 40 {
        return Err("Component name must be 40 characters or fewer".to_string());
    }
    Ok(trimmed.to_string())
}

#[tauri::command]
fn create_template_component(template_id: i64, label: String, created_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    let label = clean_component_label(&label)?;
    let duplicate: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM template_components WHERE template_id = ?1 AND LOWER(label) = LOWER(?2)",
            rusqlite::params![template_id, &label],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if duplicate > 0 {
        return Err(format!("This template already has a component named \"{}\"", label));
    }
    let next_order: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(display_order), 0) + 1 FROM template_components WHERE template_id = ?1",
            [template_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO template_components (template_id, label, display_order, active, created_by, created_at) VALUES (?1, ?2, ?3, 1, ?4, ?5)",
        rusqlite::params![template_id, label, next_order, created_by.trim(), chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    Ok("Component added".to_string())
}

#[tauri::command]
fn rename_template_component(id: i64, label: String) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_components", id)?)?;
    let label = clean_component_label(&label)?;
    let template_id: i64 = conn
        .query_row("SELECT template_id FROM template_components WHERE id = ?1", [id], |row| row.get(0))
        .map_err(|_| "Component not found".to_string())?;
    let duplicate: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM template_components WHERE template_id = ?1 AND id != ?2 AND LOWER(label) = LOWER(?3)",
            rusqlite::params![template_id, id, &label],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if duplicate > 0 {
        return Err(format!("This template already has a component named \"{}\"", label));
    }
    conn.execute("UPDATE template_components SET label = ?1 WHERE id = ?2", rusqlite::params![label, id])
        .map_err(|e| e.to_string())?;
    Ok("Component renamed".to_string())
}

#[tauri::command]
fn set_template_component_active(id: i64, active: bool) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_components", id)?)?;
    conn.execute(
        "UPDATE template_components SET active = ?1 WHERE id = ?2",
        rusqlite::params![active as i32, id],
    )
    .map_err(|e| e.to_string())?;
    Ok(if active { "Component activated".to_string() } else { "Component deactivated".to_string() })
}

// A component that already has reports can only be deactivated, never deleted, so its
// inspection history stays attached to it.
#[tauri::command]
fn delete_template_component(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_components", id)?)?;
    let used: i64 = conn
        .query_row("SELECT COUNT(*) FROM mri_reports WHERE component_id = ?1", [id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if used > 0 {
        return Err("This component already has reports, so it cannot be deleted. Deactivate it instead.".to_string());
    }
    conn.execute("DELETE FROM template_components WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Component deleted".to_string())
}

#[tauri::command]
fn delete_asset(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    // FB-009 / FB-015: a unit with MR-I reports is kept (MR records must be kept, manual §8.2),
    // and the reason is given in plain words.
    let reports: i64 = conn
        .query_row("SELECT COUNT(*) FROM mri_reports WHERE asset_id = ?1", [id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if reports > 0 {
        return Err(format!(
            "This unit has {} MR-I report{}, which MMS must keep, so it can't be deleted. Switch it to inactive instead. For beta test data, the Administrator can first remove the reports in Data tools \u{203a} Data purging (approved MOC needed).",
            reports,
            if reports == 1 { "" } else { "s" }
        ));
    }
    // All or nothing: counters, tag history and exemptions go only if the unit itself goes.
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM maintenance_triggers WHERE asset_id=?1", [id])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM asset_tag_history WHERE asset_id=?1", [id])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM asset_moc_exemptions WHERE asset_id=?1", [id])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM assets WHERE id=?1", [id]).map_err(|e| {
        let m = e.to_string();
        if m.contains("FOREIGN KEY") {
            "This unit is still linked to other records in MMS, so it can't be deleted. Switch it to inactive instead.".to_string()
        } else {
            m
        }
    })?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok("Asset deleted".to_string())
}

#[tauri::command]
fn get_asset_triggers(asset_id: i64) -> Result<Vec<Trigger>, String> {
    let conn = get_connection()?;
    // Refresh CA's elapsed-days count before reading -- it accrues from real time, not
    // from report events, so it can't rely on being synced anywhere else. Cheap no-op for
    // assets with no enabled CA trigger.
    sync_ca_triggers(&conn, asset_id);
    let mut stmt = conn.prepare(
        "SELECT id, asset_id, mr_level, trigger_type, enabled, interval_value, warning_value, running_value, tally_value
         FROM maintenance_triggers WHERE asset_id = ?1 ORDER BY mr_level, trigger_type"
    ).map_err(|e| e.to_string())?;

    let triggers = stmt
        .query_map([asset_id], |row| {
            Ok(Trigger {
                id: row.get(0)?,
                asset_id: row.get(1)?,
                mr_level: row.get(2)?,
                trigger_type: row.get(3)?,
                enabled: row.get::<_, i32>(4)? != 0,
                interval_value: row.get(5)?,
                warning_value: row.get(6)?,
                running_value: row.get(7)?,
                tally_value: row.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(triggers)
}

#[derive(Serialize, Deserialize)]
struct TriggerUpdate {
    id: i64,
    enabled: bool,
    interval_value: i64,
    warning_value: i64,
    running_value: i64,
}

#[tauri::command]
fn update_trigger(update: TriggerUpdate) -> Result<String, String> {
    let conn = get_connection()?;
    conn.execute(
        "UPDATE maintenance_triggers SET enabled=?1, interval_value=?2, warning_value=?3, running_value=?4 WHERE id=?5",
        rusqlite::params![update.enabled as i32, update.interval_value, update.warning_value, update.running_value, update.id],
    ).map_err(|e| e.to_string())?;
    Ok("Trigger updated".to_string())
}

// Zeroes out the running total on maintenance triggers -- the counters that the asset
// cards read (e.g. Engine Hours, Distance Travelled) -- either for one asset or across
// every asset. Deliberately only touches running_value: interval/warning thresholds and
// the enabled flag are configuration, not accumulated totals, so a reset shouldn't disturb
// them. Used from the Data Purge screen when starting fresh data collection.
#[tauri::command]
fn reset_trigger_running_values(asset_id: Option<i64>) -> Result<String, String> {
    let conn = get_connection()?;
    let count = if let Some(id) = asset_id {
        conn.execute(
            "UPDATE maintenance_triggers SET running_value = 0 WHERE asset_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?
    } else {
        conn.execute("UPDATE maintenance_triggers SET running_value = 0", [])
            .map_err(|e| e.to_string())?
    };
    // CA doesn't just reset to 0 like the others -- it's recomputed from last_reset_date on
    // every read (see sync_ca_triggers), so without also moving last_reset_date to today it
    // would snap right back to the old elapsed-day count on the next get_asset_triggers call.
    if let Some(id) = asset_id {
        let _ = conn.execute(
            "UPDATE maintenance_triggers SET last_reset_date = date('now') WHERE asset_id = ?1 AND trigger_type = 'CA'",
            [id],
        );
    } else {
        let _ = conn.execute(
            "UPDATE maintenance_triggers SET last_reset_date = date('now') WHERE trigger_type = 'CA'",
            [],
        );
    }
    Ok(format!("{} trigger running total(s) reset to zero", count))
}

// Beta "Clean slate" (Administrator, Data Purging): removes every MR-I report and everything
// hung off it (faults, decisions, repairs, reminders, on-site repairs, attachments, action
// log), clears MOC exemptions and tag history, zeroes the trigger running totals and returns
// every asset to Green, so MR-I can be tested again from a clean start. Templates, assets,
// trigger thresholds, users and reference data are kept. One transaction: all or nothing.
#[tauri::command]
fn clean_slate_mri(
    changed_by: String,
    user_id: i64,
    moc_reference: String,
    moc_approved_by: String,
) -> Result<String, String> {
    let changed_by = changed_by.trim();
    if changed_by.is_empty() {
        return Err("Your name is required to run Clean slate".to_string());
    }
    let conn = get_connection()?;
    let deleted_by = mr_delete_authority(&conn, user_id, &moc_reference, &moc_approved_by)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    // FB-026: record every report being removed, with the MOC that authorised it.
    tx.execute(
        "INSERT INTO mri_report_deletion_log (report_id, asset_code, report_status, submitted_by, submitted_date, deleted_by, moc_reference, moc_approved_by, method, deleted_at)
         SELECT r.id, a.asset_code, r.status, r.submitted_by, r.submitted_date, ?1, ?2, ?3, 'Clean slate', ?4
         FROM mri_reports r LEFT JOIN assets a ON a.id = r.asset_id",
        rusqlite::params![deleted_by, moc_reference.trim(), moc_approved_by.trim(), chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    let report_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM mri_reports", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    // Children first, so no row is left pointing at a deleted parent.
    for table in [
        "mri_fault_reminders",
        "mri_fault_decision_log",
        "mri_fault_rectifications",
        "mri_onsite_repair_log",
        "mri_fault_approvals",
        "mri_checklist_action_log",
        "mri_report_attachments",
        "mri_report_header_values",
        "mri_report_checklist_results",
        "mri_report_mid_values",
        "mri_report_footer_values",
        "mri_reports",
        "asset_moc_exemptions",
        "asset_tag_history",
    ] {
        tx.execute(&format!("DELETE FROM {}", table), [])
            .map_err(|e| format!("Could not clear {}: {}", table, e))?;
    }
    let trigger_count = tx
        .execute("UPDATE maintenance_triggers SET running_value = 0", [])
        .map_err(|e| e.to_string())?;
    // CA is recomputed from last_reset_date on every read (see reset_trigger_running_values).
    tx.execute(
        "UPDATE maintenance_triggers SET last_reset_date = date('now') WHERE trigger_type = 'CA'",
        [],
    )
    .map_err(|e| e.to_string())?;
    let asset_ids: Vec<i64> = {
        let mut stmt = tx.prepare("SELECT id FROM assets").map_err(|e| e.to_string())?;
        let ids = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        ids
    };
    for asset_id in &asset_ids {
        set_asset_tag(
            &tx,
            *asset_id,
            "Green",
            "Clean slate by Administrator: all MR-I reports cleared",
            None,
            changed_by,
        )?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(format!(
        "Clean slate done: {} MR-I report(s) removed, {} trigger running total(s) reset, {} asset(s) set to Green",
        report_count,
        trigger_count,
        asset_ids.len()
    ))
}

#[derive(Serialize, Deserialize)]
struct ChecklistItem {
    id: i64,
    code: String,
    description: String,
    level: String,
    active: bool,
}

#[tauri::command]
fn get_checklist_items() -> Result<Vec<ChecklistItem>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, code, description, level, active FROM checklist_databank WHERE COALESCE(adhoc, 0) = 0 ORDER BY level, code"
    ).map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([], |row| {
            Ok(ChecklistItem {
                id: row.get(0)?,
                code: row.get(1)?,
                description: row.get(2)?,
                level: row.get(3)?,
                active: row.get::<_, i32>(4)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

fn valid_level(level: &str) -> bool {
    matches!(level, "MR-I" | "MR-II" | "MR-III")
}

#[derive(Serialize, Deserialize)]
struct NewChecklistItem {
    code: String,
    description: String,
    level: String,
}

#[tauri::command]
fn create_checklist_item(item: NewChecklistItem) -> Result<String, String> {
    let conn = get_connection()?;
    let code = item.code.trim();
    let description = item.description.trim();
    let level = item.level.trim();
    if code.is_empty() || description.is_empty() {
        return Err("Checklist code and description cannot be empty".to_string());
    }
    if !valid_level(level) {
        return Err(format!(
            "Invalid level '{}' — must be MR-I, MR-II, or MR-III",
            level
        ));
    }
    let existing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM checklist_databank WHERE code = ?1",
            [code],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if existing > 0 {
        return Err(format!("Checklist code '{}' already exists", code));
    }
    conn.execute(
        "INSERT INTO checklist_databank (code, description, level, active) VALUES (?1, ?2, ?3, 1)",
        rusqlite::params![code, description, level],
    )
    .map_err(|e| e.to_string())?;
    Ok("Checklist item created".to_string())
}

#[tauri::command]
fn update_checklist_item(item: ChecklistItem) -> Result<String, String> {
    let conn = get_connection()?;
    let code = item.code.trim();
    let description = item.description.trim();
    let level = item.level.trim();
    if code.is_empty() || description.is_empty() {
        return Err("Checklist code and description cannot be empty".to_string());
    }
    if !valid_level(level) {
        return Err(format!(
            "Invalid level '{}' — must be MR-I, MR-II, or MR-III",
            level
        ));
    }
    conn.execute(
        "UPDATE checklist_databank SET code = ?1, description = ?2, level = ?3, active = ?4 WHERE id = ?5",
        rusqlite::params![code, description, level, item.active as i32, item.id],
    ).map_err(|e| e.to_string())?;
    Ok("Checklist item updated".to_string())
}

#[tauri::command]
fn bulk_create_checklist_items(items: Vec<NewChecklistItem>) -> Result<String, String> {
    let conn = get_connection()?;
    let mut added = 0;
    let mut skipped = 0;

    for item in items {
        let code = item.code.trim().to_string();
        let description = item.description.trim().to_string();
        let level = item.level.trim().to_string();
        if code.is_empty() || description.is_empty() || !valid_level(&level) {
            skipped += 1;
            continue;
        }
        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM checklist_databank WHERE code = ?1",
                [&code],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if existing > 0 {
            skipped += 1;
            continue;
        }
        conn.execute(
            "INSERT INTO checklist_databank (code, description, level, active) VALUES (?1, ?2, ?3, 1)",
            rusqlite::params![code, description, level],
        ).map_err(|e| e.to_string())?;
        added += 1;
    }

    Ok(format!(
        "{} added, {} skipped (duplicates, empty, or invalid level)",
        added, skipped
    ))
}

// Why a question, group or MR-I template can't be deleted, or None when it can. Used by every
// path that deletes them (their own screens, Data purge and the Data Browser):
// - a question (checklist_databank) or group (checklist_sections) used on any MR-I template,
//   Draft templates included;
// - an MR-I template once units of its kind are in the Asset Registry or reports were made with it.
fn delete_block_reason(conn: &Connection, table: &str, id: i64) -> Result<Option<String>, String> {
    // FB-026: MR-I reports are only deleted from Data Purging, by the Administrator with an MOC.
    if table == "mri_reports" {
        return Ok(Some("MR-I reports can only be deleted by the Administrator from Data tools › Data purging, against an approved MOC.".to_string()));
    }
    let (what, column) = match table {
        "checklist_databank" => ("question", "checklist_item_id"),
        "checklist_sections" => ("group", "section_id"),
        "mri_templates" => {
            // FB-018: a unit variant is used by the units given it; a standard by the others of its kind.
            let asset_count: i64 = conn
                .query_row(
                    "SELECT CASE WHEN t.is_variant = 1
                        THEN (SELECT COUNT(*) FROM assets WHERE mri_template_id = t.id)
                        ELSE (SELECT COUNT(*) FROM assets WHERE asset_type_id = t.asset_type_id AND mri_template_id IS NULL) END
                     FROM mri_templates t WHERE t.id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            let report_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM mri_reports WHERE template_id = ?1", [id], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            if asset_count > 0 || report_count > 0 {
                return Ok(Some(format!(
                    "This template is in use ({} unit(s) of its kind, {} MR-I report(s)) and can't be deleted. Set it to Not in use instead.",
                    asset_count, report_count
                )));
            }
            return Ok(None);
        }
        _ => return Ok(None),
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT DISTINCT t.template_name FROM template_checklist_items tci
             JOIN mri_templates t ON t.id = tci.template_id
             WHERE tci.{} = ?1 ORDER BY t.template_name",
            column
        ))
        .map_err(|e| e.to_string())?;
    let used_by = stmt
        .query_map([id], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if used_by.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "This {} is used in {} and can't be deleted. Remove it from {} first.",
        what,
        used_by.join(", "),
        if used_by.len() == 1 { "that template" } else { "those templates" }
    )))
}

#[tauri::command]
fn delete_checklist_item(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    if let Some(reason) = delete_block_reason(&conn, "checklist_databank", id)? {
        return Err(reason);
    }
    conn.execute("DELETE FROM checklist_databank WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Checklist item deleted".to_string())
}

#[derive(Serialize, Deserialize)]
struct ChecklistSection {
    id: i64,
    name: String,
}

#[tauri::command]
fn get_checklist_sections() -> Result<Vec<ChecklistSection>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, name FROM checklist_sections ORDER BY name")
        .map_err(|e| e.to_string())?;
    let sections = stmt
        .query_map([], |row| {
            Ok(ChecklistSection {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(sections)
}

#[tauri::command]
fn create_checklist_section(name: String) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Section name cannot be empty".to_string());
    }
    let existing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM checklist_sections WHERE name = ?1",
            [trimmed],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if existing > 0 {
        return Err(format!("Section '{}' already exists", trimmed));
    }
    conn.execute(
        "INSERT INTO checklist_sections (name) VALUES (?1)",
        [trimmed],
    )
    .map_err(|e| e.to_string())?;
    Ok("Section created".to_string())
}

#[tauri::command]
fn update_checklist_section(id: i64, name: String) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Section name cannot be empty".to_string());
    }
    conn.execute(
        "UPDATE checklist_sections SET name = ?1 WHERE id = ?2",
        rusqlite::params![trimmed, id],
    )
    .map_err(|e| e.to_string())?;
    Ok("Section updated".to_string())
}

#[tauri::command]
fn delete_checklist_section(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    if let Some(reason) = delete_block_reason(&conn, "checklist_sections", id)? {
        return Err(reason);
    }
    conn.execute("DELETE FROM checklist_sections WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Section deleted".to_string())
}

#[tauri::command]
fn bulk_create_checklist_sections(names: Vec<String>) -> Result<String, String> {
    let conn = get_connection()?;
    let mut added = 0;
    let mut skipped = 0;

    for name in names {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            skipped += 1;
            continue;
        }
        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM checklist_sections WHERE name = ?1",
                [&trimmed],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if existing > 0 {
            skipped += 1;
            continue;
        }
        conn.execute(
            "INSERT INTO checklist_sections (name) VALUES (?1)",
            [&trimmed],
        )
        .map_err(|e| e.to_string())?;
        added += 1;
    }

    Ok(format!(
        "{} added, {} skipped (duplicates or empty)",
        added, skipped
    ))
}

#[derive(Serialize, Deserialize)]
struct AssetType {
    id: i64,
    description: String,
    active: bool,
    created_by: String,
    created_date: String,
    updated_by: String,
    updated_date: String,
    icon: String,
}

#[tauri::command]
fn get_asset_types() -> Result<Vec<AssetType>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, description, active, created_by, created_date, updated_by, updated_date, icon FROM asset_types ORDER BY description"
    ).map_err(|e| e.to_string())?;
    let types = stmt
        .query_map([], |row| {
            Ok(AssetType {
                id: row.get(0)?,
                description: row.get(1)?,
                active: row.get::<_, i32>(2)? != 0,
                created_by: row.get(3)?,
                created_date: row.get(4)?,
                updated_by: row.get(5)?,
                updated_date: row.get(6)?,
                icon: row.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(types)
}

#[tauri::command]
fn create_asset_type(description: String) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return Err("Asset type description cannot be empty".to_string());
    }
    let existing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM asset_types WHERE description = ?1",
            [trimmed],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if existing > 0 {
        return Err(format!("Asset type '{}' already exists", trimmed));
    }
    let now = chrono_now();
    conn.execute(
        "INSERT INTO asset_types (description, active, created_by, created_date, updated_by, updated_date)
         VALUES (?1, 1, 'local user', ?2, 'local user', ?2)",
        rusqlite::params![trimmed, now],
    ).map_err(|e| e.to_string())?;
    Ok("Asset type created".to_string())
}

#[tauri::command]
fn update_asset_type(
    id: i64,
    description: String,
    active: bool,
    icon: String,
) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return Err("Asset type description cannot be empty".to_string());
    }
    let now = chrono_now();
    conn.execute(
        "UPDATE asset_types SET description = ?1, active = ?2, updated_by = 'local user', updated_date = ?3, icon = ?4 WHERE id = ?5",
        rusqlite::params![trimmed, active as i32, now, icon, id],
    ).map_err(|e| e.to_string())?;
    Ok("Asset type updated".to_string())
}

#[tauri::command]
fn bulk_create_asset_types(descriptions: Vec<String>) -> Result<String, String> {
    let conn = get_connection()?;
    let mut added = 0;
    let mut skipped = 0;

    for description in descriptions {
        let trimmed = description.trim().to_string();
        if trimmed.is_empty() {
            skipped += 1;
            continue;
        }
        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM asset_types WHERE description = ?1",
                [&trimmed],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if existing > 0 {
            skipped += 1;
            continue;
        }
        let now = chrono_now();
        conn.execute(
            "INSERT INTO asset_types (description, active, created_by, created_date, updated_by, updated_date)
             VALUES (?1, 1, 'local user', ?2, 'local user', ?2)",
            rusqlite::params![trimmed, now],
        ).map_err(|e| e.to_string())?;
        added += 1;
    }

    Ok(format!(
        "{} added, {} skipped (duplicates or empty)",
        added, skipped
    ))
}

#[tauri::command]
fn delete_asset_type(id: i64) -> Result<String, String> {
    let conn = get_connection()?;

    let asset_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM assets WHERE asset_type_id = ?1",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    let template_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_templates WHERE asset_type_id = ?1",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if asset_count > 0 || template_count > 0 {
        let mut parts = Vec::new();
        if asset_count > 0 {
            parts.push(format!("{} unit{}", asset_count, if asset_count == 1 { "" } else { "s" }));
        }
        if template_count > 0 {
            parts.push(format!("{} MR-I template{}", template_count, if template_count == 1 { "" } else { "s" }));
        }
        // FB-009: plain words, and what to do instead.
        return Err(format!(
            "This kind of unit can't be deleted because {} still use{} it. Change or remove those first, or switch this kind of unit off instead.",
            parts.join(" and "),
            if asset_count + template_count == 1 { "s" } else { "" }
        ));
    }

    conn.execute("DELETE FROM asset_types WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Asset type deleted".to_string())
}

// FB-009: what still uses a kind of unit, checked before the delete is offered.
#[derive(Serialize)]
struct AssetTypeUsage {
    units: i64,
    unit_codes: Vec<String>,
    templates: i64,
    reports: i64,
}

#[tauri::command]
fn get_asset_type_usage(id: i64) -> Result<AssetTypeUsage, String> {
    let conn = get_connection()?;
    let count = |sql: &str| -> Result<i64, String> { conn.query_row(sql, [id], |row| row.get(0)).map_err(|e| e.to_string()) };
    let units = count("SELECT COUNT(*) FROM assets WHERE asset_type_id = ?1")?;
    let templates = count("SELECT COUNT(*) FROM mri_templates WHERE asset_type_id = ?1")?;
    let reports = count("SELECT COUNT(*) FROM mri_reports r JOIN assets a ON a.id = r.asset_id WHERE a.asset_type_id = ?1")?;
    let mut stmt = conn
        .prepare("SELECT asset_code FROM assets WHERE asset_type_id = ?1 ORDER BY asset_code LIMIT 5")
        .map_err(|e| e.to_string())?;
    let unit_codes = stmt
        .query_map([id], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(AssetTypeUsage { units, unit_codes, templates, reports })
}

#[derive(Serialize, Deserialize)]
struct FieldCatalogItem {
    id: i64,
    label: String,
}

#[tauri::command]
fn get_header_fields() -> Result<Vec<FieldCatalogItem>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, label FROM header_field_catalog ORDER BY id")
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([], |row| {
            Ok(FieldCatalogItem {
                id: row.get(0)?,
                label: row.get(1)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn add_header_field(label: String) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("Field label cannot be empty".to_string());
    }
    conn.execute(
        "INSERT OR IGNORE INTO header_field_catalog (label) VALUES (?1)",
        [trimmed],
    )
    .map_err(|e| e.to_string())?;
    Ok("Header field added".to_string())
}

#[tauri::command]
fn get_mid_fields() -> Result<Vec<FieldCatalogItem>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, label FROM mid_field_catalog ORDER BY id")
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([], |row| {
            Ok(FieldCatalogItem {
                id: row.get(0)?,
                label: row.get(1)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn add_mid_field(label: String) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("Field label cannot be empty".to_string());
    }
    conn.execute(
        "INSERT OR IGNORE INTO mid_field_catalog (label) VALUES (?1)",
        [trimmed],
    )
    .map_err(|e| e.to_string())?;
    Ok("Mid field added".to_string())
}

#[tauri::command]
fn get_footer_fields() -> Result<Vec<FieldCatalogItem>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, label FROM footer_field_catalog ORDER BY id")
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([], |row| {
            Ok(FieldCatalogItem {
                id: row.get(0)?,
                label: row.get(1)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn add_footer_field(label: String) -> Result<String, String> {
    let conn = get_connection()?;
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("Field label cannot be empty".to_string());
    }
    conn.execute(
        "INSERT OR IGNORE INTO footer_field_catalog (label) VALUES (?1)",
        [trimmed],
    )
    .map_err(|e| e.to_string())?;
    Ok("Footer field added".to_string())
}

fn valid_template_status(status: &str) -> bool {
    matches!(status, "Draft" | "Active" | "Inactive")
}

// ---------------------------------------------------------------- MR-I template approval (TPL-2)
// Agreed with Mr. Kamil, 24 Nov 2026: the Maintenance Supervisor creates and changes templates,
// the Maintenance Manager / FSM endorses or rejects them, and the Regional Maintenance Manager /
// RSDM approves them. Only an approved template can be put in use.

// Once: templates already in use count as approved (Jess, 24 Nov); the Maintenance Supervisor
// gets template editing; endorsing goes to the FSM and the Regional role.
fn template_approval_upgrade(conn: &Connection) -> Result<(), String> {
    conn.execute("CREATE TABLE IF NOT EXISTS app_migrations (name TEXT PRIMARY KEY)", [])
        .map_err(|e| e.to_string())?;
    let done: i64 = conn
        .query_row("SELECT COUNT(*) FROM app_migrations WHERE name = 'template_approval'", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if done > 0 {
        return Ok(());
    }
    let now = chrono_now();
    conn.execute(
        "INSERT INTO mri_template_approval_log (template_id, action, by_user_id, by_name, at, note)
         SELECT id, 'Approved', NULL, 'MMS', ?1, 'Approved at upgrade (in use before the approval workflow)'
         FROM mri_templates WHERE status = 'Active'",
        [&now],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("UPDATE mri_templates SET approval = 'Approved' WHERE status = 'Active'", [])
        .map_err(|e| e.to_string())?;
    for (role, code) in [
        ("Maintenance Supervisor", "mri_templates.edit"),
        ("Maintenance Manager / FSM", "mri_templates.endorse"),
        (REGIONAL_ROLE, "mri_templates.endorse"),
        (REGIONAL_ROLE, "mri_templates.approve"),
    ] {
        conn.execute(
            "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, ?2)",
            rusqlite::params![role, code],
        )
        .map_err(|e| e.to_string())?;
    }
    conn.execute("INSERT OR IGNORE INTO app_migrations (name) VALUES ('template_approval')", [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn template_state(conn: &Connection, template_id: i64) -> Result<(String, String, Option<i64>), String> {
    conn.query_row(
        "SELECT status, approval, superseded_by FROM mri_templates WHERE id = ?1",
        [template_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .map_err(|_| "Template not found".to_string())
}

/// Only a draft that is not in use can be changed. Anything else is either waiting for review
/// or approved; an approved template is changed by starting a new version.
fn template_edit_guard(conn: &Connection, template_id: i64) -> Result<(), String> {
    let (status, approval, superseded) = template_state(conn, template_id)?;
    if superseded.is_some() {
        return Err("This version of the template has been replaced by a newer approved version and can't be changed.".to_string());
    }
    match approval.as_str() {
        "Submitted" => Err("This template is waiting for the Maintenance Manager / FSM to endorse it, so it can't be changed now.".to_string()),
        "Endorsed" => Err("This template is waiting for the Regional Maintenance Manager to approve it, so it can't be changed now.".to_string()),
        "Approved" => Err("This template is approved. To change it, use \"Change this template\" on the MR-I templates screen; the approved version stays in use until the change is approved.".to_string()),
        _ if status == "Active" => Err("This template is in use. To change it, use \"Change this template\" on the MR-I templates screen.".to_string()),
        _ => Ok(()),
    }
}

fn template_id_of(conn: &Connection, table: &str, id: i64) -> Result<i64, String> {
    conn.query_row(&format!("SELECT template_id FROM {} WHERE id = ?1", table), [id], |row| row.get(0))
        .map_err(|_| "Not found".to_string())
}

fn template_user_name(conn: &Connection, user_id: i64) -> Result<String, String> {
    conn.query_row("SELECT name FROM app_users WHERE id = ?1", [user_id], |row| row.get(0))
        .map_err(|_| "Unknown user".to_string())
}

fn log_template_action(conn: &Connection, template_id: i64, action: &str, user_id: Option<i64>, name: &str, note: Option<&str>) -> Result<(), String> {
    conn.execute(
        "INSERT INTO mri_template_approval_log (template_id, action, by_user_id, by_name, at, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![template_id, action, user_id, name, chrono_now(), note.map(|n| n.trim()).filter(|n| !n.is_empty())],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Serialize)]
struct TemplateApprovalEntry {
    id: i64,
    template_id: i64,
    action: String,
    by_name: Option<String>,
    at: String,
    note: Option<String>,
}

#[tauri::command]
fn get_mri_template_approval_log(template_id: i64) -> Result<Vec<TemplateApprovalEntry>, String> {
    let conn = get_connection()?;
    // A version's history includes the versions before it.
    let mut ids = vec![template_id];
    let mut cur = template_id;
    for _ in 0..50 {
        let prev: Option<i64> = conn
            .query_row("SELECT revision_of FROM mri_templates WHERE id = ?1", [cur], |row| row.get(0))
            .unwrap_or(None);
        match prev {
            Some(p) => { ids.push(p); cur = p; }
            None => break,
        }
    }
    let list = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let mut stmt = conn
        .prepare(&format!(
            "SELECT id, template_id, action, by_name, at, note FROM mri_template_approval_log WHERE template_id IN ({}) ORDER BY CAST(at AS INTEGER), id",
            list
        ))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(TemplateApprovalEntry { id: row.get(0)?, template_id: row.get(1)?, action: row.get(2)?, by_name: row.get(3)?, at: row.get(4)?, note: row.get(5)? })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn submit_mri_template(template_id: i64, user_id: i64, note: Option<String>) -> Result<String, String> {
    let conn = get_connection()?;
    if !user_has_permission(&conn, user_id, "mri_templates.edit") {
        return Err("You don't have the right to create or change MR-I templates.".to_string());
    }
    template_edit_guard(&conn, template_id)?;
    let questions: i64 = conn
        .query_row("SELECT COUNT(*) FROM template_checklist_items WHERE template_id = ?1 AND adhoc_report_id IS NULL", [template_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if questions == 0 {
        return Err("Add at least one checklist question before sending the template for review.".to_string());
    }
    let name = template_user_name(&conn, user_id)?;
    conn.execute(
        "UPDATE mri_templates SET approval = 'Submitted', updated_by = ?1, updated_date = ?2 WHERE id = ?3",
        rusqlite::params![name, chrono_now(), template_id],
    )
    .map_err(|e| e.to_string())?;
    log_template_action(&conn, template_id, "Submitted", Some(user_id), &name, note.as_deref())?;
    // Step 33 (8.10): email the next person in the template workflow.
    mail::notify_template_step(&conn, template_id, &name);
    Ok("Sent to the Maintenance Manager / FSM for review".to_string())
}

#[tauri::command]
fn endorse_mri_template(template_id: i64, user_id: i64, note: Option<String>) -> Result<String, String> {
    let conn = get_connection()?;
    if !user_has_permission(&conn, user_id, "mri_templates.endorse") {
        return Err("Only the Maintenance Manager / FSM can endorse MR-I templates.".to_string());
    }
    let (_, approval, _) = template_state(&conn, template_id)?;
    if approval != "Submitted" {
        return Err("Only a template sent for review can be endorsed.".to_string());
    }
    let name = template_user_name(&conn, user_id)?;
    conn.execute("UPDATE mri_templates SET approval = 'Endorsed' WHERE id = ?1", [template_id])
        .map_err(|e| e.to_string())?;
    log_template_action(&conn, template_id, "Endorsed", Some(user_id), &name, note.as_deref())?;
    // Step 33 (8.10): email the next person in the template workflow.
    mail::notify_template_step(&conn, template_id, &name);
    Ok("Endorsed and sent to the Regional Maintenance Manager for approval".to_string())
}

#[tauri::command]
fn reject_mri_template(template_id: i64, user_id: i64, note: String) -> Result<String, String> {
    let conn = get_connection()?;
    if note.trim().is_empty() {
        return Err("Say why the template is sent back.".to_string());
    }
    let (_, approval, _) = template_state(&conn, template_id)?;
    let allowed = match approval.as_str() {
        "Submitted" => user_has_permission(&conn, user_id, "mri_templates.endorse"),
        "Endorsed" => user_has_permission(&conn, user_id, "mri_templates.approve"),
        _ => return Err("Only a template under review can be sent back.".to_string()),
    };
    if !allowed {
        return Err("You can't send this template back at this step.".to_string());
    }
    let name = template_user_name(&conn, user_id)?;
    conn.execute("UPDATE mri_templates SET approval = 'Draft' WHERE id = ?1", [template_id])
        .map_err(|e| e.to_string())?;
    log_template_action(&conn, template_id, "Rejected", Some(user_id), &name, Some(note.as_str()))?;
    // Step 33 (8.10): email the next person in the template workflow.
    mail::notify_template_step(&conn, template_id, &name);
    Ok("Sent back to the Maintenance Supervisor".to_string())
}

#[tauri::command]
fn approve_mri_template(template_id: i64, user_id: i64, note: Option<String>) -> Result<String, String> {
    let conn = get_connection()?;
    if !user_has_permission(&conn, user_id, "mri_templates.approve") {
        return Err("Only the Regional Maintenance Manager / RSDM can approve MR-I templates.".to_string());
    }
    let (_, approval, _) = template_state(&conn, template_id)?;
    if approval != "Endorsed" {
        return Err("Only a template endorsed by the Maintenance Manager / FSM can be approved.".to_string());
    }
    let name = template_user_name(&conn, user_id)?;
    let revision_of: Option<i64> = conn
        .query_row("SELECT revision_of FROM mri_templates WHERE id = ?1", [template_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    // One template in use per kind of unit (the version this one replaces is switched off below).
    if let Some(other) = other_template_in_use(&conn, template_id, revision_of)? {
        return Err(format!(
            "\"{}\" is already in use for this kind of unit. Only one template can be in use per kind of unit: set it to Not in use first.",
            other
        ));
    }
    let now = chrono_now();
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    if let Some(old) = revision_of {
        // FB-018: units given the old version of a unit variant move to the new version.
        tx.execute("UPDATE assets SET mri_template_id = ?1 WHERE mri_template_id = ?2", rusqlite::params![template_id, old])
            .map_err(|e| e.to_string())?;
        // Parts (components) keep their ids across versions, so open reports, carried-forward
        // faults and the one-open-report rule still match by part. Same label = same part.
        let new_parts: Vec<(i64, String, i64, i64)> = {
            let mut st = tx
                .prepare("SELECT id, label, display_order, active FROM template_components WHERE template_id = ?1")
                .map_err(|e| e.to_string())?;
            let v = st
                .query_map([template_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            v
        };
        for (nid, label, order, active) in new_parts {
            let old_part: Option<i64> = tx
                .query_row("SELECT id FROM template_components WHERE template_id = ?1 AND label = ?2", rusqlite::params![old, label], |row| row.get(0))
                .ok();
            if let Some(oid) = old_part {
                tx.execute("DELETE FROM template_components WHERE id = ?1", [nid]).map_err(|e| e.to_string())?;
                tx.execute(
                    "UPDATE template_components SET template_id = ?1, display_order = ?2, active = ?3 WHERE id = ?4",
                    rusqlite::params![template_id, order, active, oid],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        // Parts left out of the new version move with it, switched off, so their history stays.
        tx.execute("UPDATE template_components SET template_id = ?1, active = 0 WHERE template_id = ?2", rusqlite::params![template_id, old])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE mri_templates SET status = 'Inactive', superseded_by = ?1, updated_by = ?2, updated_date = ?3 WHERE id = ?4",
            rusqlite::params![template_id, name, now, old],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.execute(
        "UPDATE mri_templates SET approval = 'Approved', status = 'Active', updated_by = ?1, updated_date = ?2 WHERE id = ?3",
        rusqlite::params![name, now, template_id],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    log_template_action(&conn, template_id, "Approved", Some(user_id), &name, note.as_deref())?;
    if let Some(old) = revision_of {
        log_template_action(&conn, old, "Replaced", Some(user_id), &name, Some("Replaced by the newly approved version"))?;
    }
    // Step 33 (8.10): email the person who sent it for review (the new version's log entry).
    {
        let approved_log: Option<i64> = conn
            .query_row("SELECT MAX(id) FROM mri_template_approval_log WHERE template_id = ?1 AND action = 'Approved'", [template_id], |r| r.get(0))
            .ok()
            .flatten();
        if let Some(c) = approved_log.and_then(|id| mail::compose_template_step(&conn, id)) {
            mail::queue_template_email(&conn, template_id, c, &name);
        }
    }
    Ok("Approved and in use".to_string())
}

/// Start a change to an approved template: a full copy as the next version, in Draft. The
/// approved version stays in use until the new one is approved.
#[tauri::command]
fn create_mri_template_revision(template_id: i64, user_id: i64) -> Result<i64, String> {
    let conn = get_connection()?;
    if !user_has_permission(&conn, user_id, "mri_templates.edit") {
        return Err("You don't have the right to create or change MR-I templates.".to_string());
    }
    let (name, asset_type_id, approval, version, superseded): (String, i64, String, i64, Option<i64>) = conn
        .query_row(
            "SELECT template_name, asset_type_id, approval, version, superseded_by FROM mri_templates WHERE id = ?1",
            [template_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .map_err(|_| "Template not found".to_string())?;
    if approval != "Approved" || superseded.is_some() {
        return Err("Only the current approved version of a template can be changed this way.".to_string());
    }
    let open: i64 = conn
        .query_row("SELECT COUNT(*) FROM mri_templates WHERE revision_of = ?1 AND approval != 'Approved'", [template_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if open > 0 {
        return Err("A new version of this template is already being prepared. Open it from the MR-I templates screen.".to_string());
    }
    let who = template_user_name(&conn, user_id)?;
    let now = chrono_now();
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO mri_templates (template_name, asset_type_id, status, created_by, created_date, updated_by, updated_date, approval, version, revision_of)
         VALUES (?1, ?2, 'Draft', ?3, ?4, ?3, ?4, 'Draft', ?5, ?6)",
        rusqlite::params![name, asset_type_id, who, now, version + 1, template_id],
    )
    .map_err(|e| e.to_string())?;
    let new_id = tx.last_insert_rowid();
    // FB-018: a new version of a unit variant is a unit variant too.
    tx.execute("UPDATE mri_templates SET is_variant = (SELECT is_variant FROM mri_templates WHERE id = ?2) WHERE id = ?1", rusqlite::params![new_id, template_id])
        .map_err(|e| e.to_string())?;
    copy_template_content(&tx, template_id, new_id, &now)?;
    tx.commit().map_err(|e| e.to_string())?;
    log_template_action(&conn, new_id, "Version started", Some(user_id), &who, Some(&format!("Version {} started from version {}", version + 1, version)))?;
    Ok(new_id)
}

#[derive(Serialize)]
struct TemplateTask {
    template_id: i64,
    template_name: String,
    version: i64,
    /// endorse | approve | sent_back
    kind: String,
    last_by: Option<String>,
    last_at: Option<String>,
    last_note: Option<String>,
}

/// Templates waiting for the signed-in user: to endorse (FSM), to approve (Regional), or sent
/// back to the person who submitted them.
#[tauri::command]
fn get_my_template_tasks(user_id: i64) -> Result<Vec<TemplateTask>, String> {
    let conn = get_connection()?;
    let can_endorse = user_has_permission(&conn, user_id, "mri_templates.endorse");
    let can_approve = user_has_permission(&conn, user_id, "mri_templates.approve");
    let mut stmt = conn
        .prepare(
            "SELECT t.id, t.template_name, t.version, t.approval,
                    l.action, l.by_name, l.at, l.note,
                    (SELECT s.by_user_id FROM mri_template_approval_log s WHERE s.template_id = t.id AND s.action = 'Submitted' ORDER BY s.id DESC LIMIT 1)
             FROM mri_templates t
             LEFT JOIN mri_template_approval_log l ON l.id = (SELECT MAX(id) FROM mri_template_approval_log WHERE template_id = t.id)
             WHERE t.approval IN ('Submitted', 'Endorsed') OR (t.approval = 'Draft' AND l.action = 'Rejected')
             ORDER BY t.template_name",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?, row.get::<_, Option<String>>(5)?, row.get::<_, Option<String>>(6)?, row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<i64>>(8)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (id, name, version, approval, _action, by, at, note, submitter) in rows {
        let kind = match approval.as_str() {
            "Submitted" if can_endorse => "endorse",
            "Endorsed" if can_approve => "approve",
            "Draft" if submitter == Some(user_id) => "sent_back",
            _ => continue,
        };
        out.push(TemplateTask { template_id: id, template_name: name, version, kind: kind.to_string(), last_by: by, last_at: at, last_note: note });
    }
    Ok(out)
}

#[derive(Serialize, Deserialize)]
struct MriTemplate {
    id: i64,
    template_name: String,
    asset_type_id: i64,
    status: String,
    created_by: String,
    created_date: String,
    updated_by: String,
    updated_date: String,
    approval: String,
    version: i64,
    revision_of: Option<i64>,
    superseded_by: Option<i64>,
    // FB-018: an extra template for a kind, used only by the units it is given to.
    is_variant: bool,
}

#[tauri::command]
fn get_mri_templates() -> Result<Vec<MriTemplate>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, template_name, asset_type_id, status, created_by, created_date, updated_by, updated_date, approval, version, revision_of, superseded_by, is_variant
         FROM mri_templates ORDER BY template_name, version"
    ).map_err(|e| e.to_string())?;
    let templates = stmt
        .query_map([], |row| {
            Ok(MriTemplate {
                id: row.get(0)?,
                template_name: row.get(1)?,
                asset_type_id: row.get(2)?,
                status: row.get(3)?,
                created_by: row.get(4)?,
                created_date: row.get(5)?,
                updated_by: row.get(6)?,
                updated_date: row.get(7)?,
                approval: row.get(8)?,
                version: row.get(9)?,
                revision_of: row.get(10)?,
                superseded_by: row.get(11)?,
                is_variant: row.get::<_, i64>(12)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(templates)
}

// FB-018: a unit's own template must be an approved, current unit variant of the unit's kind.
fn check_unit_template(conn: &Connection, asset_type_id: Option<i64>, template_id: Option<i64>) -> Result<(), String> {
    let Some(tid) = template_id else { return Ok(()) };
    let row: Option<(i64, i64, String, Option<i64>)> = conn
        .query_row(
            "SELECT asset_type_id, is_variant, approval, superseded_by FROM mri_templates WHERE id = ?1",
            [tid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    match row {
        None => Err("The chosen MR-I checklist no longer exists. Choose another one.".to_string()),
        Some((kind, variant, approval, superseded)) => {
            if Some(kind) != asset_type_id {
                Err("The chosen MR-I checklist belongs to another kind of unit. Choose one for this kind.".to_string())
            } else if variant == 0 {
                Err("Leave MR-I checklist on Standard to use this kind's standard template.".to_string())
            } else if approval != "Approved" || superseded.is_some() {
                Err("The chosen MR-I checklist is not approved yet, so it can't be given to a unit.".to_string())
            } else {
                Ok(())
            }
        }
    }
}

// Copies everything inside a template (header, mid and footer fields, parts, checklist questions,
// drawing and its points) from one template to another. Used for new versions and unit variants.
fn copy_template_content(tx: &rusqlite::Transaction, template_id: i64, new_id: i64, now: &str) -> Result<(), String> {
    tx.execute(
        "INSERT INTO template_header_fields (template_id, header_field_id, label_override, data_type, required, display_order, default_value)
         SELECT ?1, header_field_id, label_override, data_type, required, display_order, default_value FROM template_header_fields WHERE template_id = ?2",
        rusqlite::params![new_id, template_id],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO template_mid_fields (template_id, mid_field_id, display_order) SELECT ?1, mid_field_id, display_order FROM template_mid_fields WHERE template_id = ?2",
        rusqlite::params![new_id, template_id],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO template_footer_fields (template_id, footer_field_id, display_order) SELECT ?1, footer_field_id, display_order FROM template_footer_fields WHERE template_id = ?2",
        rusqlite::params![new_id, template_id],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO template_components (template_id, label, display_order, active, created_by, created_at)
         SELECT ?1, label, display_order, active, created_by, ?3 FROM template_components WHERE template_id = ?2",
        rusqlite::params![new_id, template_id, now],
    )
    .map_err(|e| e.to_string())?;
    // Checklist questions (not the one-report "Other faults"), keeping a map for the drawing.
    let items: Vec<(i64, i64, Option<i64>, Option<String>, i64, i64)> = {
        let mut st = tx
            .prepare("SELECT id, checklist_item_id, section_id, severity, display_order, required FROM template_checklist_items WHERE template_id = ?1 AND adhoc_report_id IS NULL")
            .map_err(|e| e.to_string())?;
        let v = st
            .query_map([template_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        v
    };
    let mut item_map = std::collections::HashMap::new();
    for (old_id, cid, section, severity, order, required) in items {
        tx.execute(
            "INSERT INTO template_checklist_items (template_id, checklist_item_id, section_id, severity, display_order, required) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![new_id, cid, section, severity, order, required],
        )
        .map_err(|e| e.to_string())?;
        item_map.insert(old_id, tx.last_insert_rowid());
    }
    tx.execute(
        "INSERT INTO template_drawings (template_id, image_data, updated_date) SELECT ?1, image_data, ?3 FROM template_drawings WHERE template_id = ?2",
        rusqlite::params![new_id, template_id, now],
    )
    .map_err(|e| e.to_string())?;
    let spots: Vec<(i64, f64, f64, Option<String>, i64)> = {
        let mut st = tx
            .prepare("SELECT id, x, y, label, display_order FROM template_drawing_hotspots WHERE template_id = ?1")
            .map_err(|e| e.to_string())?;
        let v = st
            .query_map([template_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        v
    };
    for (sid, x, y, label, order) in spots {
        tx.execute(
            "INSERT INTO template_drawing_hotspots (template_id, x, y, label, display_order) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![new_id, x, y, label, order],
        )
        .map_err(|e| e.to_string())?;
        let nsid = tx.last_insert_rowid();
        let linked: Vec<i64> = {
            let mut st = tx
                .prepare("SELECT template_checklist_item_id FROM template_drawing_hotspot_items WHERE hotspot_id = ?1")
                .map_err(|e| e.to_string())?;
            let v = st
                .query_map([sid], |row| row.get(0))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            v
        };
        for old_item in linked {
            if let Some(new_item) = item_map.get(&old_item) {
                tx.execute(
                    "INSERT OR IGNORE INTO template_drawing_hotspot_items (hotspot_id, template_checklist_item_id) VALUES (?1, ?2)",
                    rusqlite::params![nsid, new_item],
                )
                .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// FB-018: start a unit variant of a kind of unit as a full copy of an approved template, in Draft.
/// It goes through the normal review and approval, then is assigned to units in the Asset Registry.
#[tauri::command]
fn copy_mri_template(source_id: i64, new_name: String, user_id: i64) -> Result<i64, String> {
    let conn = get_connection()?;
    if !user_has_permission(&conn, user_id, "mri_templates.edit") {
        return Err("You don't have the right to create or change MR-I templates.".to_string());
    }
    let name = new_name.trim().to_string();
    if name.is_empty() {
        return Err("Give the new checklist a name.".to_string());
    }
    let (source_name, asset_type_id): (String, i64) = conn
        .query_row("SELECT template_name, asset_type_id FROM mri_templates WHERE id = ?1", [source_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| "Template not found".to_string())?;
    let taken: i64 = conn
        .query_row("SELECT COUNT(*) FROM mri_templates WHERE template_name = ?1 AND superseded_by IS NULL", [&name], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if taken > 0 {
        return Err(format!("A template called \"{}\" already exists. Choose another name.", name));
    }
    let who = template_user_name(&conn, user_id)?;
    let now = chrono_now();
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO mri_templates (template_name, asset_type_id, status, created_by, created_date, updated_by, updated_date, approval, version, is_variant)
         VALUES (?1, ?2, 'Draft', ?3, ?4, ?3, ?4, 'Draft', 1, 1)",
        rusqlite::params![name, asset_type_id, who, now],
    )
    .map_err(|e| e.to_string())?;
    let new_id = tx.last_insert_rowid();
    copy_template_content(&tx, source_id, new_id, &now)?;
    tx.commit().map_err(|e| e.to_string())?;
    log_template_action(&conn, new_id, "Created", Some(user_id), &who, Some(&format!("Unit variant copied from \"{}\"", source_name)))?;
    Ok(new_id)
}

// One MR-I template per kind of unit. A kind's "current" template is any version that is not
// replaced (superseded) and is not a pending change of another version (those replace it later).
fn current_template_for_kind(conn: &Connection, asset_type_id: i64) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT template_name FROM mri_templates
         WHERE asset_type_id = ?1 AND superseded_by IS NULL AND is_variant = 0
           AND (revision_of IS NULL OR approval = 'Approved')
         ORDER BY id LIMIT 1",
        [asset_type_id],
        |row| row.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e.to_string()) })
}

// Another template of the same kind already in use (ignoring `except`, e.g. the version a change replaces).
fn other_template_in_use(conn: &Connection, template_id: i64, except: Option<i64>) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT o.template_name FROM mri_templates o
         JOIN mri_templates t ON t.id = ?1 AND o.asset_type_id = t.asset_type_id AND t.is_variant = 0
         WHERE o.id != ?1 AND o.status = 'Active' AND o.superseded_by IS NULL AND o.is_variant = 0 AND (?2 IS NULL OR o.id != ?2)
         ORDER BY o.id LIMIT 1",
        rusqlite::params![template_id, except],
        |row| row.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e.to_string()) })
}

#[derive(Serialize, Deserialize)]
struct NewMriTemplate {
    template_name: String,
    asset_type_id: i64,
}

#[tauri::command]
fn create_mri_template(template: NewMriTemplate) -> Result<i64, String> {
    let conn = get_connection()?;
    let name = template.template_name.trim();
    if name.is_empty() {
        return Err("Template name cannot be empty".to_string());
    }
    // One template per kind of unit: a change goes through "Change this template".
    if let Some(existing) = current_template_for_kind(&conn, template.asset_type_id)? {
        return Err(format!(
            "This kind of unit already has a template (\"{}\"). Each kind of unit has one template: use Change this template on it instead.",
            existing
        ));
    }
    let now = chrono_now();
    conn.execute(
        "INSERT INTO mri_templates (template_name, asset_type_id, status, created_by, created_date, updated_by, updated_date)
         VALUES (?1, ?2, 'Draft', 'local user', ?3, 'local user', ?3)",
        rusqlite::params![name, template.asset_type_id, now],
    ).map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

#[tauri::command]
fn update_mri_template_status(id: i64, status: String) -> Result<String, String> {
    let conn = get_connection()?;
    let status = status.trim();
    if !valid_template_status(status) {
        return Err(format!(
            "Invalid status '{}' — must be Draft, Active, or Inactive",
            status
        ));
    }
    if status == "Active" {
        let (_, approval, superseded) = template_state(&conn, id)?;
        if superseded.is_some() {
            return Err("This version has been replaced by a newer approved version and can't be put back in use.".to_string());
        }
        if approval != "Approved" {
            return Err("Only an approved template can be put in use. Send it for review: Maintenance Manager / FSM endorses, Regional Maintenance Manager approves.".to_string());
        }
        if let Some(other) = other_template_in_use(&conn, id, None)? {
            return Err(format!(
                "\"{}\" is already in use for this kind of unit. Only one template can be in use per kind of unit: set it to Not in use first.",
                other
            ));
        }
    }
    let now = chrono_now();
    conn.execute(
        "UPDATE mri_templates SET status = ?1, updated_by = 'local user', updated_date = ?2 WHERE id = ?3",
        rusqlite::params![status, now, id],
    ).map_err(|e| e.to_string())?;
    Ok("Template status updated".to_string())
}

#[tauri::command]
fn rename_mri_template(id: i64, template_name: String) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, id)?;
    let name = template_name.trim();
    if name.is_empty() {
        return Err("Template name cannot be empty".to_string());
    }
    let now = chrono_now();
    conn.execute(
        "UPDATE mri_templates SET template_name = ?1, updated_by = 'local user', updated_date = ?2 WHERE id = ?3",
        rusqlite::params![name, now, id],
    ).map_err(|e| e.to_string())?;
    Ok("Template renamed".to_string())
}

#[tauri::command]
fn delete_mri_template(id: i64) -> Result<String, String> {
    let conn = get_connection()?;

    let (_, approval, _) = template_state(&conn, id)?;
    if approval == "Submitted" || approval == "Endorsed" {
        return Err("This template is under review and can't be deleted now.".to_string());
    }
    let is_new_version_draft: bool = conn
        .query_row("SELECT revision_of IS NOT NULL AND approval = 'Draft' FROM mri_templates WHERE id = ?1", [id], |row| row.get(0))
        .unwrap_or(false);
    if !is_new_version_draft {
        if let Some(reason) = delete_block_reason(&conn, "mri_templates", id)? {
            return Err(reason);
        }
    }
    conn.execute("DELETE FROM mri_template_approval_log WHERE template_id = ?1", [id])
        .map_err(|e| e.to_string())?;

    conn.execute(
        "DELETE FROM template_header_fields WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM template_checklist_items WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM template_mid_fields WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM template_footer_fields WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM template_components WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;

    // Inlined from delete_template_drawing() rather than calling it directly -- that
    // function opens its own connection via get_connection(), which would try to
    // re-lock the shared connection this function is already holding and deadlock.
    let mut drawing_stmt = conn
        .prepare("SELECT id FROM template_drawing_hotspots WHERE template_id = ?1")
        .map_err(|e| e.to_string())?;
    let hotspot_ids: Vec<i64> = drawing_stmt
        .query_map([id], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(drawing_stmt);
    for hid in hotspot_ids {
        conn.execute(
            "DELETE FROM template_drawing_hotspot_items WHERE hotspot_id = ?1",
            [hid],
        )
        .map_err(|e| e.to_string())?;
    }
    conn.execute(
        "DELETE FROM template_drawing_hotspots WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM template_drawings WHERE template_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;

    let report_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_reports WHERE template_id = ?1",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if report_count > 0 {
        return Err(format!(
            "Cannot delete — {} MR-I report(s) were filed using this template. Set it to Inactive instead to preserve report history.",
            report_count
        ));
    }

    conn.execute("DELETE FROM mri_templates WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Template deleted".to_string())
}

#[derive(Serialize, Deserialize)]
struct TemplateHeaderField {
    id: i64,
    template_id: i64,
    header_field_id: i64,
    label_override: Option<String>,
    data_type: String,
    required: bool,
    display_order: i64,
    default_value: Option<String>,
}

#[tauri::command]
fn get_template_header_fields(template_id: i64) -> Result<Vec<TemplateHeaderField>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, template_id, header_field_id, label_override, data_type, required, display_order, default_value
         FROM template_header_fields WHERE template_id = ?1 ORDER BY display_order"
    ).map_err(|e| e.to_string())?;
    let fields = stmt
        .query_map([template_id], |row| {
            Ok(TemplateHeaderField {
                id: row.get(0)?,
                template_id: row.get(1)?,
                header_field_id: row.get(2)?,
                label_override: row.get(3)?,
                data_type: row.get(4)?,
                required: row.get::<_, i32>(5)? != 0,
                display_order: row.get(6)?,
                default_value: row.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(fields)
}

#[tauri::command]
fn add_template_header_field(
    template_id: i64,
    header_field_id: i64,
    display_order: i64,
) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    conn.execute(
        "INSERT OR IGNORE INTO template_header_fields (template_id, header_field_id, data_type, required, display_order)
         VALUES (?1, ?2, 'text', 0, ?3)",
        rusqlite::params![template_id, header_field_id, display_order],
    ).map_err(|e| e.to_string())?;
    Ok("Header field added to template".to_string())
}

#[tauri::command]
fn remove_template_header_field(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_header_fields", id)?)?;
    conn.execute("DELETE FROM template_header_fields WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Header field removed from template".to_string())
}

#[tauri::command]
fn update_template_header_field(field: TemplateHeaderField) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_header_fields", field.id)?)?;
    conn.execute(
        "UPDATE template_header_fields SET label_override = ?1, data_type = ?2, required = ?3, display_order = ?4, default_value = ?5 WHERE id = ?6",
        rusqlite::params![field.label_override, field.data_type, field.required as i32, field.display_order, field.default_value, field.id],
    ).map_err(|e| e.to_string())?;
    Ok("Header field updated".to_string())
}

#[derive(Serialize, Deserialize)]
struct TemplateChecklistItem {
    id: i64,
    template_id: i64,
    checklist_item_id: i64,
    section_id: Option<i64>,
    severity: Option<String>,
    display_order: i64,
    required: bool,
}

fn valid_severity(s: &str) -> bool {
    matches!(s, "Minor" | "Moderate" | "Critical")
}

// ---- FB-024 (RFSM approved): faults not on the checklist ("Other faults") ----
// Switched off on 24 Nov 2026 (Jess): MR-I is done strictly by the approved checklist template,
// so no new Other faults can be added. Faults already recorded stay and keep their workflow.
const OTHER_FAULTS_ALLOWED: bool = false;
// Tier 1 may add a fault that isn't on the template's checklist and set its severity. It is
// stored as a checklist item that belongs to this one report (adhoc_report_id), so it follows
// the same review, repair, history and dashboard path as any other fault, and never shows on
// the template, in the Checklist Bank or on other reports.
#[derive(Serialize)]
struct MriOtherFault {
    template_checklist_item_id: i64,
    description: String,
}

#[tauri::command]
fn get_mri_other_faults(report_id: i64) -> Result<Vec<MriOtherFault>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT tci.id, cd.description FROM template_checklist_items tci
             JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
             WHERE tci.adhoc_report_id = ?1 ORDER BY tci.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([report_id], |r| Ok(MriOtherFault { template_checklist_item_id: r.get(0)?, description: r.get(1)? }))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn add_mri_other_fault(
    report_id: i64,
    description: String,
    severity: String,
    issue_details: Option<String>,
    reported_by: Option<String>,
) -> Result<i64, String> {
    if !OTHER_FAULTS_ALLOWED {
        return Err("Faults can only be recorded on the approved checklist. MR-I follows the approved template; ask the Maintenance Supervisor to add a missing check to the template.".to_string());
    }
    let conn = get_connection()?;
    let desc = description.trim();
    if desc.is_empty() {
        return Err("Describe the fault.".to_string());
    }
    let sev = severity.trim();
    if !valid_severity(sev) {
        return Err("Pick how serious the fault is (Minor, Moderate or Major / Critical).".to_string());
    }
    let (template_id, status): (i64, String) = conn
        .query_row("SELECT template_id, status FROM mri_reports WHERE id = ?1", [report_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| "Report not found".to_string())?;
    if status != "Draft" && status != "Submitted" {
        return Err("Faults can be added only until the report is endorsed.".to_string());
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let next: i64 = tx
        .query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM checklist_databank", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO checklist_databank (code, description, level, active, adhoc) VALUES (?1, ?2, 'MR-I', 1, 1)",
        rusqlite::params![format!("OTHER-R{}-{}", report_id, next), desc],
    )
    .map_err(|e| e.to_string())?;
    let item_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO template_checklist_items (template_id, checklist_item_id, section_id, severity, display_order, required, adhoc_report_id)
         VALUES (?1, ?2, NULL, ?3, 100000, 0, ?4)",
        rusqlite::params![template_id, item_id, sev, report_id],
    )
    .map_err(|e| e.to_string())?;
    let tci_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO mri_report_checklist_results (report_id, template_checklist_item_id, status, severity, issue_details, action_taken, date_observed, closure_status, reported_by, reported_at, repaired_on_site)
         VALUES (?1, ?2, 'Fail', ?3, ?4, NULL, date('now', 'localtime'), 'Pending', ?5, datetime('now', 'localtime'), 0)",
        rusqlite::params![report_id, tci_id, sev, issue_details.as_deref().map(str::trim), reported_by.as_deref()],
    )
    .map_err(|e| e.to_string())?;
    if status != "Draft" {
        // FB-006: added after submission (by the Job Supervisor) -- part of the audit trail.
        log_report_edit(&tx, report_id, "Other faults", desc, "Fault added", None, Some(sev), reported_by.as_deref());
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(tci_id)
}

// Only while the report is still a draft; after sending, a fault is changed, not removed.
#[tauri::command]
fn delete_mri_other_fault(template_checklist_item_id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    let found: Option<(i64, i64, String)> = conn
        .query_row(
            "SELECT tci.adhoc_report_id, tci.checklist_item_id, r.status FROM template_checklist_items tci
             JOIN mri_reports r ON r.id = tci.adhoc_report_id WHERE tci.id = ?1",
            [template_checklist_item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let (report_id, item_id, status) = match found {
        Some(f) => f,
        None => return Err("That fault was not found.".to_string()),
    };
    if status != "Draft" {
        return Err("A fault can be removed only before the report is sent.".to_string());
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM mri_report_attachments WHERE report_id = ?1 AND template_checklist_item_id = ?2", rusqlite::params![report_id, template_checklist_item_id]).map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM mri_report_checklist_results WHERE report_id = ?1 AND template_checklist_item_id = ?2", rusqlite::params![report_id, template_checklist_item_id]).map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM template_checklist_items WHERE id = ?1", [template_checklist_item_id]).map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM checklist_databank WHERE id = ?1 AND adhoc = 1", [item_id]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok("Fault removed".to_string())
}

#[tauri::command]
fn get_template_checklist_items(template_id: i64) -> Result<Vec<TemplateChecklistItem>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, template_id, checklist_item_id, section_id, severity, display_order, required
         FROM template_checklist_items WHERE template_id = ?1 AND adhoc_report_id IS NULL ORDER BY display_order",
        )
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([template_id], |row| {
            Ok(TemplateChecklistItem {
                id: row.get(0)?,
                template_id: row.get(1)?,
                checklist_item_id: row.get(2)?,
                section_id: row.get(3)?,
                severity: row.get(4)?,
                display_order: row.get(5)?,
                required: row.get::<_, i32>(6)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn add_template_checklist_item(
    template_id: i64,
    checklist_item_id: i64,
    display_order: i64,
) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    conn.execute(
        "INSERT OR IGNORE INTO template_checklist_items (template_id, checklist_item_id, required, display_order)
         VALUES (?1, ?2, 0, ?3)",
        rusqlite::params![template_id, checklist_item_id, display_order],
    ).map_err(|e| e.to_string())?;
    Ok("Checklist item added to template".to_string())
}

#[tauri::command]
fn remove_template_checklist_item(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_checklist_items", id)?)?;
    // A hotspot can point at this checklist item — drop those links first so no
    // hotspot is left referencing a checklist item that no longer exists.
    conn.execute(
        "DELETE FROM template_drawing_hotspot_items WHERE template_checklist_item_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM template_checklist_items WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Checklist item removed from template".to_string())
}

#[tauri::command]
fn update_template_checklist_item(item: TemplateChecklistItem) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_checklist_items", item.id)?)?;
    if let Some(sev) = &item.severity {
        if !sev.is_empty() && !valid_severity(sev) {
            return Err(format!(
                "Invalid severity '{}' — must be Minor, Moderate, or Critical",
                sev
            ));
        }
    }
    conn.execute(
        "UPDATE template_checklist_items SET section_id = ?1, severity = ?2, display_order = ?3, required = ?4 WHERE id = ?5",
        rusqlite::params![item.section_id, item.severity, item.display_order, item.required as i32, item.id],
    ).map_err(|e| e.to_string())?;
    Ok("Checklist item updated".to_string())
}

// --- Template equipment drawing + hotspots ---

#[derive(Serialize, Deserialize)]
struct TemplateDrawing {
    id: i64,
    template_id: i64,
    image_data: String,
    updated_date: String,
}

#[tauri::command]
fn get_template_drawing(template_id: i64) -> Result<Option<TemplateDrawing>, String> {
    let conn = get_connection()?;
    conn.query_row(
        "SELECT id, template_id, image_data, updated_date FROM template_drawings WHERE template_id = ?1",
        [template_id],
        |row| {
            Ok(TemplateDrawing {
                id: row.get(0)?,
                template_id: row.get(1)?,
                image_data: row.get(2)?,
                updated_date: row.get(3)?,
            })
        },
    )
    .ok()
    .map_or(Ok(None), |d| Ok(Some(d)))
}

#[tauri::command]
fn set_template_drawing(template_id: i64, image_data: String) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    if image_data.trim().is_empty() {
        return Err("Image data cannot be empty".to_string());
    }
    let now = chrono_now();
    conn.execute(
        "INSERT INTO template_drawings (template_id, image_data, updated_date) VALUES (?1, ?2, ?3)
         ON CONFLICT(template_id) DO UPDATE SET image_data = excluded.image_data, updated_date = excluded.updated_date",
        rusqlite::params![template_id, image_data, now],
    )
    .map_err(|e| e.to_string())?;
    Ok("Drawing saved".to_string())
}

#[tauri::command]
fn delete_template_drawing(template_id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    let mut stmt = conn
        .prepare("SELECT id FROM template_drawing_hotspots WHERE template_id = ?1")
        .map_err(|e| e.to_string())?;
    let hotspot_ids: Vec<i64> = stmt
        .query_map([template_id], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);
    for hid in hotspot_ids {
        conn.execute(
            "DELETE FROM template_drawing_hotspot_items WHERE hotspot_id = ?1",
            [hid],
        )
        .map_err(|e| e.to_string())?;
    }
    conn.execute(
        "DELETE FROM template_drawing_hotspots WHERE template_id = ?1",
        [template_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM template_drawings WHERE template_id = ?1",
        [template_id],
    )
    .map_err(|e| e.to_string())?;
    Ok("Drawing removed".to_string())
}

#[derive(Serialize, Deserialize)]
struct Hotspot {
    id: i64,
    template_id: i64,
    x: f64,
    y: f64,
    label: Option<String>,
    display_order: i64,
    checklist_item_ids: Vec<i64>,
}

#[tauri::command]
fn get_template_drawing_hotspots(template_id: i64) -> Result<Vec<Hotspot>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, template_id, x, y, label, display_order
             FROM template_drawing_hotspots WHERE template_id = ?1 ORDER BY display_order",
        )
        .map_err(|e| e.to_string())?;
    let mut hotspots = stmt
        .query_map([template_id], |row| {
            Ok(Hotspot {
                id: row.get(0)?,
                template_id: row.get(1)?,
                x: row.get(2)?,
                y: row.get(3)?,
                label: row.get(4)?,
                display_order: row.get(5)?,
                checklist_item_ids: Vec::new(),
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut item_stmt = conn
        .prepare("SELECT template_checklist_item_id FROM template_drawing_hotspot_items WHERE hotspot_id = ?1")
        .map_err(|e| e.to_string())?;
    for h in hotspots.iter_mut() {
        h.checklist_item_ids = item_stmt
            .query_map([h.id], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
    }
    Ok(hotspots)
}

#[derive(Serialize, Deserialize)]
struct NewHotspot {
    template_id: i64,
    x: f64,
    y: f64,
    label: Option<String>,
    display_order: i64,
}

#[tauri::command]
fn create_hotspot(hotspot: NewHotspot) -> Result<i64, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, hotspot.template_id)?;
    conn.execute(
        "INSERT INTO template_drawing_hotspots (template_id, x, y, label, display_order) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![hotspot.template_id, hotspot.x, hotspot.y, hotspot.label, hotspot.display_order],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

#[tauri::command]
fn update_hotspot(id: i64, x: f64, y: f64, label: Option<String>) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_drawing_hotspots", id)?)?;
    conn.execute(
        "UPDATE template_drawing_hotspots SET x = ?1, y = ?2, label = ?3 WHERE id = ?4",
        rusqlite::params![x, y, label, id],
    )
    .map_err(|e| e.to_string())?;
    Ok("Hotspot updated".to_string())
}

#[tauri::command]
fn delete_hotspot(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_drawing_hotspots", id)?)?;
    conn.execute(
        "DELETE FROM template_drawing_hotspot_items WHERE hotspot_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM template_drawing_hotspots WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Hotspot deleted".to_string())
}

#[tauri::command]
fn set_hotspot_checklist_items(
    hotspot_id: i64,
    checklist_item_ids: Vec<i64>,
) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_drawing_hotspots", hotspot_id)?)?;
    conn.execute(
        "DELETE FROM template_drawing_hotspot_items WHERE hotspot_id = ?1",
        [hotspot_id],
    )
    .map_err(|e| e.to_string())?;
    for item_id in checklist_item_ids {
        conn.execute(
            "INSERT OR IGNORE INTO template_drawing_hotspot_items (hotspot_id, template_checklist_item_id) VALUES (?1, ?2)",
            rusqlite::params![hotspot_id, item_id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok("Hotspot links updated".to_string())
}

#[derive(Serialize, Deserialize)]
struct TemplateMidField {
    id: i64,
    template_id: i64,
    mid_field_id: i64,
    display_order: i64,
}

#[tauri::command]
fn get_template_mid_fields(template_id: i64) -> Result<Vec<TemplateMidField>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, template_id, mid_field_id, display_order FROM template_mid_fields WHERE template_id = ?1 ORDER BY display_order"
    ).map_err(|e| e.to_string())?;
    let fields = stmt
        .query_map([template_id], |row| {
            Ok(TemplateMidField {
                id: row.get(0)?,
                template_id: row.get(1)?,
                mid_field_id: row.get(2)?,
                display_order: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(fields)
}

#[tauri::command]
fn add_template_mid_field(
    template_id: i64,
    mid_field_id: i64,
    display_order: i64,
) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    conn.execute(
        "INSERT OR IGNORE INTO template_mid_fields (template_id, mid_field_id, display_order) VALUES (?1, ?2, ?3)",
        rusqlite::params![template_id, mid_field_id, display_order],
    ).map_err(|e| e.to_string())?;
    Ok("Mid field added to template".to_string())
}

#[tauri::command]
fn remove_template_mid_field(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_mid_fields", id)?)?;
    conn.execute("DELETE FROM template_mid_fields WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Mid field removed from template".to_string())
}

#[derive(Serialize, Deserialize)]
struct TemplateFooterField {
    id: i64,
    template_id: i64,
    footer_field_id: i64,
    display_order: i64,
}

#[tauri::command]
fn get_template_footer_fields(template_id: i64) -> Result<Vec<TemplateFooterField>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, template_id, footer_field_id, display_order FROM template_footer_fields WHERE template_id = ?1 ORDER BY display_order"
    ).map_err(|e| e.to_string())?;
    let fields = stmt
        .query_map([template_id], |row| {
            Ok(TemplateFooterField {
                id: row.get(0)?,
                template_id: row.get(1)?,
                footer_field_id: row.get(2)?,
                display_order: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(fields)
}

#[tauri::command]
fn add_template_footer_field(
    template_id: i64,
    footer_field_id: i64,
    display_order: i64,
) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id)?;
    conn.execute(
        "INSERT OR IGNORE INTO template_footer_fields (template_id, footer_field_id, display_order) VALUES (?1, ?2, ?3)",
        rusqlite::params![template_id, footer_field_id, display_order],
    ).map_err(|e| e.to_string())?;
    Ok("Footer field added to template".to_string())
}

#[tauri::command]
fn remove_template_footer_field(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    template_edit_guard(&conn, template_id_of(&conn, "template_footer_fields", id)?)?;
    conn.execute("DELETE FROM template_footer_fields WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Footer field removed from template".to_string())
}

fn valid_report_status(status: &str) -> bool {
    matches!(status, "Draft" | "Submitted" | "Approved" | "Rejected")
}

#[derive(Serialize, Deserialize)]
struct MriReport {
    id: i64,
    template_id: i64,
    asset_id: i64,
    status: String,
    submitted_by: Option<String>,
    submitted_date: Option<String>,
    approved_by: Option<String>,
    approved_date: Option<String>,
    created_date: String,
    // Figure 3: cost to perform the MR, entered by the operations supervisor.
    mr_cost: Option<f64>,
    mr_cost_by: Option<String>,
    mr_cost_date: Option<String>,
    // Which positional component of the asset this report is for (None = whole asset).
    component_id: Option<i64>,
    component_label: Option<String>,
}

#[tauri::command]
fn get_mri_reports() -> Result<Vec<MriReport>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT r.id, r.template_id, r.asset_id, r.status, r.submitted_by, r.submitted_date, r.approved_by, r.approved_date, r.created_date,
                r.mr_cost, r.mr_cost_by, r.mr_cost_date, r.component_id, c.label
         FROM mri_reports r LEFT JOIN template_components c ON c.id = r.component_id
         ORDER BY r.created_date DESC"
    ).map_err(|e| e.to_string())?;
    let reports = stmt
        .query_map([], |row| {
            Ok(MriReport {
                id: row.get(0)?,
                template_id: row.get(1)?,
                asset_id: row.get(2)?,
                status: row.get(3)?,
                submitted_by: row.get(4)?,
                submitted_date: row.get(5)?,
                approved_by: row.get(6)?,
                approved_date: row.get(7)?,
                created_date: row.get(8)?,
                mr_cost: row.get(9)?,
                mr_cost_by: row.get(10)?,
                mr_cost_date: row.get(11)?,
                component_id: row.get(12)?,
                component_label: row.get(13)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(reports)
}

#[tauri::command]
fn get_mri_report(id: i64) -> Result<MriReport, String> {
    let conn = get_connection()?;
    conn.query_row(
        "SELECT r.id, r.template_id, r.asset_id, r.status, r.submitted_by, r.submitted_date, r.approved_by, r.approved_date, r.created_date,
                r.mr_cost, r.mr_cost_by, r.mr_cost_date, r.component_id, c.label
         FROM mri_reports r LEFT JOIN template_components c ON c.id = r.component_id
         WHERE r.id = ?1",
        [id],
        |row| Ok(MriReport {
            id: row.get(0)?,
            template_id: row.get(1)?,
            asset_id: row.get(2)?,
            status: row.get(3)?,
            submitted_by: row.get(4)?,
            submitted_date: row.get(5)?,
            approved_by: row.get(6)?,
            approved_date: row.get(7)?,
            created_date: row.get(8)?,
            mr_cost: row.get(9)?,
            mr_cost_by: row.get(10)?,
            mr_cost_date: row.get(11)?,
            component_id: row.get(12)?,
            component_label: row.get(13)?,
        }),
    ).map_err(|e| e.to_string())
}

// ---- Document flow (read-only) -------------------------------------------------------
// One report and everything that hangs off it: asset and tag, faults with their decision
// and repair, on-site repairs, tag changes caused by it, carried-forward faults and the
// asset's MOC exemptions. Pure SELECTs; nothing here writes.
#[derive(Serialize)]
struct FlowRepair {
    assigned_technician: Option<String>,
    parts_status: Option<String>,
    repair_date: Option<String>,
    verified_by: Option<String>,
    verified_date: Option<String>,
    tag_status: Option<String>,
    function_test_passed: Option<bool>,
    action_taken: Option<String>,
}

#[derive(Serialize)]
struct FlowLogEntry {
    action: String,
    from_severity: String,
    to_severity: Option<String>,
    reviewer: String,
    review_method: String,
    notes: Option<String>,
    recorded_by: String,
    is_provisional: bool,
    logged_at: String,
}

#[derive(Serialize)]
struct FlowFault {
    approval_id: i64,
    item_name: String,
    original_severity: String,
    decision: String,
    new_severity: Option<String>,
    reviewer: Option<String>,
    assigned_to: Option<String>,
    provisional_status: Option<String>,
    acknowledged_by: Option<String>,
    carried_to_report_id: Option<i64>,
    log_entries: i64,
    reminders: i64,
    log: Vec<FlowLogEntry>,
    repair: Option<FlowRepair>,
}

#[derive(Serialize)]
struct FlowOnsiteRepair {
    item_name: String,
    severity: Option<String>,
    action_taken: Option<String>,
    repaired_by: Option<String>,
    repaired_at: Option<String>,
}

#[derive(Serialize)]
struct FlowTagChange {
    tag_status: String,
    previous_tag_status: Option<String>,
    reason: Option<String>,
    changed_by: Option<String>,
    changed_at: Option<String>,
}

#[derive(Serialize)]
struct FlowCarried {
    approval_id: i64,
    from_report_id: i64,
    item_name: String,
}

#[derive(Serialize)]
struct FlowExemption {
    moc_reference: String,
    status: String,
    valid_from: Option<String>,
    valid_until: Option<String>,
    approved_by: Option<String>,
}

#[derive(Serialize)]
struct ReportFlow {
    report_id: i64,
    status: String,
    template_name: Option<String>,
    submitted_by: Option<String>,
    submitted_date: Option<String>,
    approved_by: Option<String>,
    approved_date: Option<String>,
    mr_cost: Option<f64>,
    mr_cost_by: Option<String>,
    mr_cost_date: Option<String>,
    asset_id: i64,
    asset_code: Option<String>,
    asset_description: Option<String>,
    asset_tag_status: Option<String>,
    country: Option<String>,
    faults: Vec<FlowFault>,
    onsite_repairs: Vec<FlowOnsiteRepair>,
    tag_changes: Vec<FlowTagChange>,
    carried_in: Vec<FlowCarried>,
    exemptions: Vec<FlowExemption>,
}

#[tauri::command]
fn get_report_flow(report_id: i64, viewer_user_id: i64) -> Result<ReportFlow, String> {
    let conn = get_connection()?;
    let mut flow = conn
        .query_row(
            "SELECT r.id, r.status, t.template_name, r.submitted_by, r.submitted_date, r.approved_by, r.approved_date,
                    r.mr_cost, r.mr_cost_by, r.mr_cost_date, r.asset_id, a.asset_code, a.asset_description, a.tag_status, a.country
             FROM mri_reports r
             LEFT JOIN mri_templates t ON t.id = r.template_id
             LEFT JOIN assets a ON a.id = r.asset_id
             WHERE r.id = ?1",
            [report_id],
            |row| {
                Ok(ReportFlow {
                    report_id: row.get(0)?,
                    status: row.get(1)?,
                    template_name: row.get(2)?,
                    submitted_by: row.get(3)?,
                    submitted_date: row.get(4)?,
                    approved_by: row.get(5)?,
                    approved_date: row.get(6)?,
                    mr_cost: row.get(7)?,
                    mr_cost_by: row.get(8)?,
                    mr_cost_date: row.get(9)?,
                    asset_id: row.get(10)?,
                    asset_code: row.get(11)?,
                    asset_description: row.get(12)?,
                    asset_tag_status: row.get(13)?,
                    country: row.get(14)?,
                    faults: Vec::new(),
                    onsite_repairs: Vec::new(),
                    tag_changes: Vec::new(),
                    carried_in: Vec::new(),
                    exemptions: Vec::new(),
                })
            },
        )
        .map_err(|e| e.to_string())?;

    // Country scoping, same rule as the review queues: a user restricted to some countries
    // cannot open the flow of a report on an asset outside them.
    if let Some(allowed) = user_country_restriction(&conn, viewer_user_id)? {
        let ok = flow.country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c));
        if !ok {
            return Err("This report is on an asset outside your country access.".to_string());
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT fa.id, COALESCE(cd.description, 'Checklist item'), COALESCE(fa.original_severity, ''), COALESCE(fa.decision, 'Pending'), fa.new_severity,
                        fa.reviewer, au.name, fa.provisional_status, fa.acknowledged_by, fa.carried_to_report_id,
                        (SELECT COUNT(*) FROM mri_fault_decision_log dl WHERE dl.fault_approval_id = fa.id),
                        fr.id, fr.assigned_technician, fr.parts_status, fr.repair_date, fr.verified_by, fr.verified_date,
                        fr.tag_status, fr.function_test_passed, fr.action_taken
                 FROM mri_fault_approvals fa
                 LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
                 LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
                 LEFT JOIN app_users au ON au.id = fa.assigned_to_user_id
                 LEFT JOIN mri_fault_rectifications fr ON fr.fault_approval_id = fa.id
                 WHERE fa.report_id = ?1
                 ORDER BY fa.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([report_id], |row| {
                let repair_id: Option<i64> = row.get(11)?;
                let repair = if repair_id.is_some() {
                    Some(FlowRepair {
                        assigned_technician: row.get(12)?,
                        parts_status: row.get(13)?,
                        repair_date: row.get(14)?,
                        verified_by: row.get(15)?,
                        verified_date: row.get(16)?,
                        tag_status: row.get(17)?,
                        function_test_passed: row.get::<_, Option<i64>>(18)?.map(|v| v != 0),
                        action_taken: row.get(19)?,
                    })
                } else {
                    None
                };
                Ok(FlowFault {
                    approval_id: row.get(0)?,
                    item_name: row.get(1)?,
                    original_severity: row.get(2)?,
                    decision: row.get(3)?,
                    new_severity: row.get(4)?,
                    reviewer: row.get(5)?,
                    assigned_to: row.get(6)?,
                    provisional_status: row.get(7)?,
                    acknowledged_by: row.get(8)?,
                    carried_to_report_id: row.get(9)?,
                    log_entries: row.get(10)?,
                    reminders: 0,
                    log: Vec::new(),
                    repair,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.faults.push(r.map_err(|e| e.to_string())?);
        }
    }

    // Audit trail per fault: every decision logged, plus how many reminders were sent.
    for f in flow.faults.iter_mut() {
        let mut stmt = conn
            .prepare(
                "SELECT action, COALESCE(from_severity, ''), to_severity, COALESCE(reviewer, ''), COALESCE(review_method, ''),
                        notes, COALESCE(recorded_by, ''), is_provisional, COALESCE(logged_at, '')
                 FROM mri_fault_decision_log WHERE fault_approval_id = ?1 ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([f.approval_id], |row| {
                Ok(FlowLogEntry {
                    action: row.get(0)?,
                    from_severity: row.get(1)?,
                    to_severity: row.get(2)?,
                    reviewer: row.get(3)?,
                    review_method: row.get(4)?,
                    notes: row.get(5)?,
                    recorded_by: row.get(6)?,
                    is_provisional: row.get::<_, i64>(7)? != 0,
                    logged_at: row.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            f.log.push(r.map_err(|e| e.to_string())?);
        }
        f.reminders = conn
            .query_row("SELECT COUNT(*) FROM mri_fault_reminders WHERE fault_approval_id = ?1", [f.approval_id], |row| row.get(0))
            .unwrap_or(0);
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(cd.description, 'Checklist item'), o.severity, o.action_taken, o.repaired_by, o.repaired_at
                 FROM mri_onsite_repair_log o
                 LEFT JOIN template_checklist_items tci ON tci.id = o.template_checklist_item_id
                 LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
                 WHERE o.report_id = ?1 ORDER BY o.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([report_id], |row| {
                Ok(FlowOnsiteRepair {
                    item_name: row.get(0)?,
                    severity: row.get(1)?,
                    action_taken: row.get(2)?,
                    repaired_by: row.get(3)?,
                    repaired_at: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.onsite_repairs.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(tag_status, ''), previous_tag_status, reason, changed_by, changed_at
                 FROM asset_tag_history WHERE report_id = ?1 ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([report_id], |row| {
                Ok(FlowTagChange {
                    tag_status: row.get(0)?,
                    previous_tag_status: row.get(1)?,
                    reason: row.get(2)?,
                    changed_by: row.get(3)?,
                    changed_at: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.tag_changes.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT fa.id, fa.report_id, COALESCE(cd.description, 'Checklist item')
                 FROM mri_fault_approvals fa
                 LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
                 LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
                 WHERE fa.carried_to_report_id = ?1 ORDER BY fa.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([report_id], |row| {
                Ok(FlowCarried {
                    approval_id: row.get(0)?,
                    from_report_id: row.get(1)?,
                    item_name: row.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.carried_in.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(moc_reference, ''), COALESCE(status, ''), valid_from, valid_until, approved_by
                 FROM asset_moc_exemptions WHERE asset_id = ?1 ORDER BY id DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([flow.asset_id], |row| {
                Ok(FlowExemption {
                    moc_reference: row.get(0)?,
                    status: row.get(1)?,
                    valid_from: row.get(2)?,
                    valid_until: row.get(3)?,
                    approved_by: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.exemptions.push(r.map_err(|e| e.to_string())?);
        }
    }

    Ok(flow)
}

// ---- Asset flow (read-only) ----------------------------------------------------------
// The same idea one level up: one asset and everything that happened to it over time --
// its reports in order, how faults were carried from one report to the next, every tag
// change, its maintenance triggers and MOC exemptions. Pure SELECTs, country-scoped.
#[derive(Serialize)]
struct AssetFlowReport {
    id: i64,
    status: String,
    template_name: Option<String>,
    submitted_by: Option<String>,
    submitted_date: Option<String>,
    approved_date: Option<String>,
    mr_cost: Option<f64>,
    fault_count: i64,
    open_fault_count: i64,
}

#[derive(Serialize)]
struct AssetFlowTagChange {
    tag_status: String,
    previous_tag_status: Option<String>,
    reason: Option<String>,
    report_id: Option<i64>,
    changed_by: Option<String>,
    changed_at: Option<String>,
}

#[derive(Serialize)]
struct AssetFlowCarry {
    item_name: String,
    from_report_id: i64,
    to_report_id: i64,
}

#[derive(Serialize)]
struct AssetFlowTrigger {
    mr_level: String,
    trigger_type: String,
    enabled: bool,
    interval_value: i64,
    warning_value: i64,
    running_value: i64,
    last_reset_date: Option<String>,
}

#[derive(Serialize)]
struct AssetFlow {
    asset_id: i64,
    asset_code: Option<String>,
    asset_description: Option<String>,
    asset_type: Option<String>,
    country: Option<String>,
    service_line: Option<String>,
    tag_status: Option<String>,
    tag_reason: Option<String>,
    reports: Vec<AssetFlowReport>,
    tag_changes: Vec<AssetFlowTagChange>,
    carries: Vec<AssetFlowCarry>,
    triggers: Vec<AssetFlowTrigger>,
    exemptions: Vec<FlowExemption>,
}

#[tauri::command]
fn get_asset_flow(asset_id: i64, viewer_user_id: i64) -> Result<AssetFlow, String> {
    let conn = get_connection()?;
    let mut flow = conn
        .query_row(
            "SELECT a.id, a.asset_code, a.asset_description, t.description, a.country, a.service_line, a.tag_status, a.tag_reason
             FROM assets a LEFT JOIN asset_types t ON t.id = a.asset_type_id
             WHERE a.id = ?1",
            [asset_id],
            |row| {
                Ok(AssetFlow {
                    asset_id: row.get(0)?,
                    asset_code: row.get(1)?,
                    asset_description: row.get(2)?,
                    asset_type: row.get(3)?,
                    country: row.get(4)?,
                    service_line: row.get(5)?,
                    tag_status: row.get(6)?,
                    tag_reason: row.get(7)?,
                    reports: Vec::new(),
                    tag_changes: Vec::new(),
                    carries: Vec::new(),
                    triggers: Vec::new(),
                    exemptions: Vec::new(),
                })
            },
        )
        .map_err(|e| e.to_string())?;

    if let Some(allowed) = user_country_restriction(&conn, viewer_user_id)? {
        let ok = flow.country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c));
        if !ok {
            return Err("This asset is outside your country access.".to_string());
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT r.id, r.status, t.template_name, r.submitted_by, r.submitted_date, r.approved_date, r.mr_cost,
                        (SELECT COUNT(*) FROM mri_fault_approvals fa WHERE fa.report_id = r.id),
                        (SELECT COUNT(*) FROM mri_fault_approvals fa
                           LEFT JOIN mri_fault_rectifications fr ON fr.fault_approval_id = fa.id
                           WHERE fa.report_id = r.id
                             AND (COALESCE(fa.decision, 'Pending') = 'Pending' OR (fr.id IS NOT NULL AND fr.verified_by IS NULL)))
                 FROM mri_reports r
                 LEFT JOIN mri_templates t ON t.id = r.template_id
                 WHERE r.asset_id = ?1
                 ORDER BY COALESCE(r.submitted_date, r.created_date), r.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([asset_id], |row| {
                Ok(AssetFlowReport {
                    id: row.get(0)?,
                    status: row.get(1)?,
                    template_name: row.get(2)?,
                    submitted_by: row.get(3)?,
                    submitted_date: row.get(4)?,
                    approved_date: row.get(5)?,
                    mr_cost: row.get(6)?,
                    fault_count: row.get(7)?,
                    open_fault_count: row.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.reports.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(tag_status, ''), previous_tag_status, reason, report_id, changed_by, changed_at
                 FROM asset_tag_history WHERE asset_id = ?1 ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([asset_id], |row| {
                Ok(AssetFlowTagChange {
                    tag_status: row.get(0)?,
                    previous_tag_status: row.get(1)?,
                    reason: row.get(2)?,
                    report_id: row.get(3)?,
                    changed_by: row.get(4)?,
                    changed_at: row.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.tag_changes.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(cd.description, 'Checklist item'), fa.report_id, fa.carried_to_report_id
                 FROM mri_fault_approvals fa
                 JOIN mri_reports r ON r.id = fa.report_id
                 LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
                 LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
                 WHERE r.asset_id = ?1 AND fa.carried_to_report_id IS NOT NULL
                 ORDER BY fa.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([asset_id], |row| {
                Ok(AssetFlowCarry {
                    item_name: row.get(0)?,
                    from_report_id: row.get(1)?,
                    to_report_id: row.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.carries.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT mr_level, trigger_type, enabled, interval_value, warning_value, running_value, last_reset_date
                 FROM maintenance_triggers WHERE asset_id = ?1 ORDER BY mr_level, trigger_type",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([asset_id], |row| {
                Ok(AssetFlowTrigger {
                    mr_level: row.get(0)?,
                    trigger_type: row.get(1)?,
                    enabled: row.get::<_, i64>(2)? != 0,
                    interval_value: row.get(3)?,
                    warning_value: row.get(4)?,
                    running_value: row.get(5)?,
                    last_reset_date: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.triggers.push(r.map_err(|e| e.to_string())?);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(moc_reference, ''), COALESCE(status, ''), valid_from, valid_until, approved_by
                 FROM asset_moc_exemptions WHERE asset_id = ?1 ORDER BY id DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([asset_id], |row| {
                Ok(FlowExemption {
                    moc_reference: row.get(0)?,
                    status: row.get(1)?,
                    valid_from: row.get(2)?,
                    valid_until: row.get(3)?,
                    approved_by: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            flow.exemptions.push(r.map_err(|e| e.to_string())?);
        }
    }

    Ok(flow)
}


// Figure 3: after the maintenance is done, the MR report is directed to the operations
// supervisor to insert the cost to perform the MR. Allowed on any submitted report (also
// after it is closed, since the cost often arrives later). Needs mri.enter_cost in the UI.
#[tauri::command]
fn set_mri_report_cost(report_id: i64, cost: f64, entered_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    let entered_by = entered_by.trim();
    if entered_by.is_empty() {
        return Err("Entered-by name is required".to_string());
    }
    if !cost.is_finite() || cost < 0.0 {
        return Err("Cost must be zero or a positive number".to_string());
    }
    let status: String = conn
        .query_row("SELECT status FROM mri_reports WHERE id = ?1", [report_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if status == "Draft" {
        return Err("The cost can be entered once the report has been submitted.".to_string());
    }
    conn.execute(
        "UPDATE mri_reports SET mr_cost = ?1, mr_cost_by = ?2, mr_cost_date = ?3 WHERE id = ?4",
        rusqlite::params![cost, entered_by, chrono_now(), report_id],
    )
    .map_err(|e| e.to_string())?;
    Ok("Cost saved".to_string())
}

// Open reports (Submitted, Endorsed or Escalated) still waiting for their MR cost, for the
// operations supervisor's list. Country-scoped like the other review queues.
#[tauri::command]
fn get_reports_awaiting_cost(viewer_user_id: i64) -> Result<Vec<ReportNeedingActionRow>, String> {
    let conn = get_connection()?;
    let restriction = user_country_restriction(&conn, viewer_user_id)?;
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.status, a.asset_code, a.asset_description, r.submitted_by, r.submitted_date,
                    (SELECT COUNT(*) FROM mri_report_checklist_results WHERE report_id = r.id AND status = 'Fail') AS issue_count,
                    a.country
             FROM mri_reports r
             JOIN assets a ON a.id = r.asset_id
             WHERE r.status IN ('Submitted', 'Endorsed', 'Escalated') AND r.mr_cost IS NULL
             ORDER BY r.submitted_date ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<ReportNeedingActionRow> = stmt
        .query_map([], |row| {
            let country: Option<String> = row.get(7)?;
            Ok((
                ReportNeedingActionRow {
                    id: row.get(0)?,
                    status: row.get(1)?,
                    asset_code: row.get(2)?,
                    asset_description: row.get(3)?,
                    submitted_by: row.get(4)?,
                    submitted_date: row.get(5)?,
                    issue_count: row.get(6)?,
                },
                country,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, country)| match &restriction {
            None => true,
            Some(allowed) => country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c)),
        })
        .map(|(row, _)| row)
        .collect();
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct NewMriReport {
    template_id: i64,
    asset_id: i64,
    #[serde(default)]
    component_id: Option<i64>,
}

#[tauri::command]
fn create_mri_report(report: NewMriReport) -> Result<i64, String> {
    let conn = get_connection()?;
    // FB-018: a unit given a unit variant uses that checklist; other units use their kind's standard.
    let unit_template: Option<i64> = conn
        .query_row("SELECT mri_template_id FROM assets WHERE id = ?1", [report.asset_id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let tpl_is_variant: i64 = conn
        .query_row("SELECT is_variant FROM mri_templates WHERE id = ?1", [report.template_id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    match unit_template {
        Some(v) if v != report.template_id => return Err("This unit has its own MR-I checklist. Start the report again so MMS uses it.".to_string()),
        None if tpl_is_variant == 1 => return Err("This checklist is a unit variant and this unit is not set to use it.".to_string()),
        _ => {}
    }

    // A template that defines components (e.g. Left / Right pump) needs the report tied to
    // one of them; a template without components takes none. Findings, faults and history
    // are then tracked per component while the asset code, template and tag stay shared.
    let component_id = report.component_id;
    let active_components: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM template_components WHERE template_id = ?1 AND active = 1",
            [report.template_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    match component_id {
        Some(cid) => {
            let valid: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM template_components WHERE id = ?1 AND template_id = ?2 AND active = 1",
                    rusqlite::params![cid, report.template_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if valid == 0 {
                return Err("The selected component does not belong to this template or is inactive.".to_string());
            }
        }
        None => {
            if active_components > 0 {
                return Err("This template has components — choose which component (for example Left or Right) this report is for.".to_string());
            }
        }
    }

    // Reuse an existing Draft for this asset+template+component if one already exists
    let existing_draft: Option<i64> = conn.query_row(
        "SELECT id FROM mri_reports WHERE asset_id = ?1 AND template_id = ?2 AND status = 'Draft' AND component_id IS ?3",
        rusqlite::params![report.asset_id, report.template_id, component_id],
        |row| row.get(0),
    ).ok();

    let report_id = if let Some(id) = existing_draft {
        id
    } else {
        // Block starting a brand new report while an earlier one on this asset is still
        // pending -- Submitted, Endorsed, or Escalated all mean the Supervisor hasn't
        // signed off and closed it yet. Draft and Approved don't block.
        let blocking: Option<(i64, String)> = conn
            .query_row(
                "SELECT id, status FROM mri_reports
                 WHERE asset_id = ?1 AND status NOT IN ('Draft', 'Approved') AND component_id IS ?2
                 LIMIT 1",
                rusqlite::params![report.asset_id, component_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok();
        if let Some((pending_id, pending_status)) = blocking {
            return Err(format!(
                "Report #{} for this asset (or component) is still {} — it must be endorsed and closed before a new MR-I report can be started for it.",
                pending_id, pending_status
            ));
        }

        let now = chrono_now();
        conn.execute(
            "INSERT INTO mri_reports (template_id, asset_id, status, created_date, component_id) VALUES (?1, ?2, 'Draft', ?3, ?4)",
            rusqlite::params![report.template_id, report.asset_id, now, component_id],
        ).map_err(|e| e.to_string())?;
        conn.last_insert_rowid()
    };

    // Link any not-yet-linked Carryforward faults from an earlier cycle on this same
    // asset+template to this report, so there's a traceable path from the original
    // Carryforward decision to the report it reappears on. Idempotent — the
    // carried_to_report_id IS NULL guard means re-running this is a no-op once linked.
    conn.execute(
        "UPDATE mri_fault_approvals
         SET carried_to_report_id = ?1
         WHERE decision = 'Carryforward'
           AND carried_to_report_id IS NULL
           AND report_id IN (
               SELECT id FROM mri_reports
               WHERE asset_id = ?2 AND template_id = ?3 AND id != ?1 AND component_id IS ?4
           )",
        rusqlite::params![report_id, report.asset_id, report.template_id, component_id],
    )
    .map_err(|e| e.to_string())?;

    Ok(report_id)
}

// Figure 2: the most recent non-draft report on an asset, when it was a Post-Job report.
// Returns (report_id, hours since it was submitted).
fn last_post_job_report(conn: &rusqlite::Connection, asset_id: i64, component_id: Option<i64>) -> Option<(i64, i64)> {
    let (id, submitted, created): (i64, Option<String>, String) = conn
        .query_row(
            "SELECT id, submitted_date, created_date FROM mri_reports
             WHERE asset_id = ?1 AND component_id IS ?2 AND status IN ('Submitted', 'Endorsed', 'Escalated', 'Approved')
             ORDER BY id DESC LIMIT 1",
            rusqlite::params![asset_id, component_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()?;
    let stage = get_compliance_stage(conn, id)?.trim().to_uppercase();
    if stage != "POST JOB" {
        return None;
    }
    let ts: i64 = submitted.or(Some(created)).and_then(|s| s.trim().parse::<i64>().ok())?;
    let now: i64 = chrono_now().parse().ok()?;
    Some((id, ((now - ts).max(0)) / 3600))
}

#[derive(Serialize, Deserialize)]
struct LastPostJobInfo {
    report_id: i64,
    hours_since: i64,
    within_72h: bool,
}

#[tauri::command]
fn get_last_post_job_info(asset_id: i64, component_id: Option<i64>) -> Result<Option<LastPostJobInfo>, String> {
    let conn = get_connection()?;
    Ok(last_post_job_report(&conn, asset_id, component_id).map(|(report_id, hours)| LastPostJobInfo {
        report_id,
        hours_since: hours,
        within_72h: hours <= 72,
    }))
}

// Figure 2, time gap <= 72 hours: start the next Pre-Mob by duplicating the last Post-Job
// report, so only minimal additional entries are needed. Per-job readings (engine hours,
// RIF, job number, distance) and any open faults are NOT copied; faults still come across
// through the normal carry-forward. Over 72 hours there is no duplication at all.
#[tauri::command]
fn create_mri_report_from_last_post_job(asset_id: i64, template_id: i64, component_id: Option<i64>) -> Result<i64, String> {
    let (source_id, hours) = {
        let conn = get_connection()?;
        last_post_job_report(&conn, asset_id, component_id)
            .ok_or("There is no previous Post-Job report on this asset to copy.".to_string())?
    };
    if hours > 72 {
        return Err(format!(
            "The last Post-Job report is {} hours old. Over 72 hours no duplication is permitted — a new Pre-Mob MR-I must be completed.",
            hours
        ));
    }

    let report_id = create_mri_report(NewMriReport { template_id, asset_id, component_id })?;

    let conn = get_connection()?;
    let already_filled: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_report_header_values WHERE report_id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if already_filled > 0 {
        return Ok(report_id);
    }

    conn.execute(
        "INSERT OR IGNORE INTO mri_report_header_values (report_id, template_header_field_id, value)
         SELECT ?1, nthf.id, v.value
         FROM mri_report_header_values v
         JOIN template_header_fields othf ON othf.id = v.template_header_field_id
         JOIN header_field_catalog hfc ON hfc.id = othf.header_field_id
         JOIN template_header_fields nthf ON nthf.template_id = ?2 AND nthf.header_field_id = hfc.id
         WHERE v.report_id = ?3
           AND LOWER(TRIM(hfc.label)) NOT IN (
               'compliance stage', 'job number', 'mr initization date', 'job operating hours',
               'previous engine hours', 'current engine hours', 'engine hours (this report)',
               'previous rif', 'current rif')",
        rusqlite::params![report_id, template_id, source_id],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "INSERT OR REPLACE INTO mri_report_header_values (report_id, template_header_field_id, value)
         SELECT ?1, thf.id, 'PREMOB'
         FROM template_header_fields thf
         JOIN header_field_catalog hfc ON hfc.id = thf.header_field_id
         WHERE thf.template_id = ?2 AND LOWER(TRIM(hfc.label)) = 'compliance stage'",
        rusqlite::params![report_id, template_id],
    )
    .map_err(|e| e.to_string())?;

    // Only the items that passed come across; the new report is still checked by hand.
    conn.execute(
        "INSERT OR IGNORE INTO mri_report_checklist_results
            (report_id, template_checklist_item_id, status, severity, issue_details, action_taken, date_observed, closure_status)
         SELECT ?1, ntci.id, 'Pass', ntci.severity, NULL, NULL, date('now', 'localtime'), 'Pending'
         FROM mri_report_checklist_results res
         JOIN template_checklist_items otci ON otci.id = res.template_checklist_item_id
         JOIN template_checklist_items ntci ON ntci.template_id = ?2 AND ntci.checklist_item_id = otci.checklist_item_id
         WHERE res.report_id = ?3 AND res.status = 'Pass'",
        rusqlite::params![report_id, template_id, source_id],
    )
    .map_err(|e| e.to_string())?;

    Ok(report_id)
}

#[derive(Serialize, Deserialize)]
struct StandbyReminderRow {
    asset_id: i64,
    component_id: Option<i64>,
    component_label: Option<String>,
    asset_code: String,
    report_id: i64,
    days_since: i64,
}

// Figure 2: equipment kept on stand-by after a Post-Job report needs a new Pre-Job MR-I on
// day 8. Lists active assets whose latest report is a Post-Job one that has reached day 8
// (7 full days old) with no draft already started.
#[tauri::command]
fn get_standby_prejob_reminders() -> Result<Vec<StandbyReminderRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, asset_code FROM assets WHERE active = 1")
        .map_err(|e| e.to_string())?;
    let assets: Vec<(i64, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);

    let mut out = Vec::new();
    for (asset_id, asset_code) in assets {
        // Check each component that has reports on this asset (or the whole asset when its
        // reports carry no component).
        let mut targets: Vec<(Option<i64>, Option<String>)> = Vec::new();
        {
            let mut cstmt = conn
                .prepare(
                    "SELECT DISTINCT r.component_id, c.label FROM mri_reports r
                     LEFT JOIN template_components c ON c.id = r.component_id
                     WHERE r.asset_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let found: Vec<(Option<i64>, Option<String>)> = cstmt
                .query_map([asset_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            targets.extend(found);
        }
        for (component_id, component_label) in targets {
            let Some((report_id, hours)) = last_post_job_report(&conn, asset_id, component_id) else { continue };
            if hours < 7 * 24 {
                continue;
            }
            let has_draft: bool = conn
                .query_row(
                    "SELECT 1 FROM mri_reports WHERE asset_id = ?1 AND status = 'Draft' AND component_id IS ?2 LIMIT 1",
                    rusqlite::params![asset_id, component_id],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if has_draft {
                continue;
            }
            out.push(StandbyReminderRow {
                asset_id,
                component_id,
                component_label,
                asset_code: asset_code.clone(),
                report_id,
                days_since: hours / 24 + 1,
            });
        }
    }
    Ok(out)
}

// ---- FB-026 (RFSM approved): deleting MR records ----
// No tier may delete MR records in normal use. Only the Administrator may, and only against
// an approved MOC authorised by the Country Manager, whose reference and approver are
// recorded. Every deleted report is written to mri_report_deletion_log for the audit trail.
fn mr_delete_authority(conn: &Connection, user_id: i64, moc_reference: &str, moc_approved_by: &str) -> Result<String, String> {
    let found: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT name, role, COALESCE(active, 1) FROM app_users WHERE id = ?1",
            [user_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let (name, role, active) = match found {
        Some(f) => f,
        None => return Err("Sign in as the Administrator to delete MR-I reports.".to_string()),
    };
    if active == 0 || role != "Administrator" {
        return Err("Only the Administrator can delete MR-I reports, and only against an approved MOC.".to_string());
    }
    if moc_reference.trim().is_empty() {
        return Err("Enter the reference of the approved MOC that authorises this deletion.".to_string());
    }
    if moc_approved_by.trim().is_empty() {
        return Err("Enter the Country Manager who approved the MOC.".to_string());
    }
    Ok(name)
}

fn log_mr_deletion(conn: &Connection, report_id: i64, deleted_by: &str, moc_reference: &str, moc_approved_by: &str, method: &str) {
    let _ = conn.execute(
        "INSERT INTO mri_report_deletion_log (report_id, asset_code, report_status, submitted_by, submitted_date, deleted_by, moc_reference, moc_approved_by, method, deleted_at)
         SELECT r.id, a.asset_code, r.status, r.submitted_by, r.submitted_date, ?2, ?3, ?4, ?5, ?6
         FROM mri_reports r LEFT JOIN assets a ON a.id = r.asset_id WHERE r.id = ?1",
        rusqlite::params![report_id, deleted_by, moc_reference.trim(), moc_approved_by.trim(), method, chrono_now()],
    );
}

#[derive(Serialize)]
struct MriReportDeletion {
    id: i64,
    report_id: i64,
    asset_code: Option<String>,
    report_status: Option<String>,
    submitted_by: Option<String>,
    submitted_date: Option<String>,
    deleted_by: String,
    moc_reference: String,
    moc_approved_by: String,
    method: String,
    deleted_at: String,
}

#[tauri::command]
fn get_mri_report_deletion_log() -> Result<Vec<MriReportDeletion>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, report_id, asset_code, report_status, submitted_by, submitted_date, deleted_by, moc_reference, moc_approved_by, method, deleted_at
             FROM mri_report_deletion_log ORDER BY id DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(MriReportDeletion {
                id: row.get(0)?,
                report_id: row.get(1)?,
                asset_code: row.get(2)?,
                report_status: row.get(3)?,
                submitted_by: row.get(4)?,
                submitted_date: row.get(5)?,
                deleted_by: row.get(6)?,
                moc_reference: row.get(7)?,
                moc_approved_by: row.get(8)?,
                method: row.get(9)?,
                deleted_at: row.get(10)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

// The old single-row delete left the report's child data behind and had no checks. MR-I
// reports are now only deleted from Data Purging (or the Asset MR-I History "delete latest"),
// by the Administrator against an approved MOC.
#[tauri::command]
fn delete_mri_report(id: i64) -> Result<String, String> {
    let _ = id;
    Err("MR-I reports can only be deleted by the Administrator from Data tools › Data purging, against an approved MOC.".to_string())
}

// True when the report's template includes the given header field (case-insensitive label).
fn template_has_header_field(conn: &rusqlite::Connection, report_id: i64, label: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM mri_reports r
         JOIN template_header_fields thf ON thf.template_id = r.template_id
         JOIN header_field_catalog hfc ON hfc.id = thf.header_field_id
         WHERE r.id = ?1 AND LOWER(TRIM(hfc.label)) = LOWER(TRIM(?2))",
        rusqlite::params![report_id, label],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

#[tauri::command]
fn submit_mri_report(id: i64, submitted_by: String) -> Result<String, String> {
    let conn = get_connection()?;

    // Manual 6.1.5: a Red-tagged unit shall not be deployed without an approved MOC
    // exemption. A Pre-Mobilization or Pre-Job inspection is the deployment gate, so those
    // two occasions cannot be submitted for a Red unit that has no valid exemption.
    // Post-Job and Yard inspections stay allowed so the unit can still be inspected and
    // repaired.
    let stage = get_compliance_stage(&conn, id)
        .map(|s| s.trim().to_uppercase())
        .unwrap_or_default();

    // Compliance Stage drives the Red-tag/MOC gate and the Job Number rule below, so a
    // report whose template has that field cannot be submitted with it left empty.
    if template_has_header_field(&conn, id, "Compliance Stage") && stage.is_empty() {
        return Err("Compliance Stage is required (Pre-Mob, Pre-Job, Post Job or Yard Inspection) before a report can be submitted.".to_string());
    }

    // FB-017: nothing is pre-selected, so every required checklist item must be answered.
    let unanswered: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM template_checklist_items tci
             WHERE tci.template_id = (SELECT template_id FROM mri_reports WHERE id = ?1)
               AND tci.required = 1
               AND (tci.adhoc_report_id IS NULL OR tci.adhoc_report_id = ?1)
               AND NOT EXISTS (
                   SELECT 1 FROM mri_report_checklist_results r
                   WHERE r.report_id = ?1 AND r.template_checklist_item_id = tci.id
                     AND r.status IN ('Pass', 'Fail'))",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if unanswered > 0 {
        return Err(format!(
            "{} required checklist item{} not answered yet. Mark each one Pass or Fail before submitting.",
            unanswered,
            if unanswered == 1 { " is" } else { "s are" }
        ));
    }

    // The Footer section (Operator, Operator Date, Supervisor, Supervisor Date) must be filled
    // in before a report can be submitted. Checkbox fields, Remarks, Green Tagged and Job
    // Ready stay optional.
    {
        let mut missing: Vec<String> = Vec::new();
        let mut stmt = conn
            .prepare(
                "SELECT c.label, COALESCE(v.value, '')
                 FROM template_footer_fields tf
                 JOIN footer_field_catalog c ON c.id = tf.footer_field_id
                 JOIN mri_reports r ON r.template_id = tf.template_id
                 LEFT JOIN mri_report_footer_values v
                        ON v.template_footer_field_id = tf.id AND v.report_id = r.id
                 WHERE r.id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (label, value) = row.map_err(|e| e.to_string())?;
            let key = label.trim().to_lowercase();
            if ["operator", "operator date", "supervisor", "supervisor date"].contains(&key.as_str())
                && value.trim().is_empty()
            {
                missing.push(label);
            }
        }
        if !missing.is_empty() {
            return Err(format!(
                "The Footer section must be completed before submitting. Missing: {}",
                missing.join(", ")
            ));
        }
    }

    // Figure 3 (Clarification 1): Pre-Mob / Pre-Job carry the Pre-Mobilization Checklist ID
    // from the Job Service Report (the job code does not exist before the job starts);
    // Post-Job carries the job code. Offline both are typed by hand and flagged for
    // checking against the JSR later. Templates without a Checklist ID field keep the
    // earlier rule (Job Number on Pre-Job).
    let mut job_number_present = false;
    if stage == "PREMOB" || stage == "PRE-JOB" {
        if template_has_header_field(&conn, id, "Pre-Mobilization Checklist ID") {
            let value = get_header_field_value(&conn, id, "Pre-Mobilization Checklist ID");
            if value.is_none() {
                return Err("Pre-Mobilization Checklist ID is required for a Pre-Mob or Pre-Job report (take it from the Job Service Report).".to_string());
            }
            job_number_present = true;
        } else if stage == "PRE-JOB" && template_has_header_field(&conn, id, "Job Number") {
            if get_header_field_value(&conn, id, "Job Number").is_none() {
                return Err("Job Number is required for a Pre-Job report (take it from the Job Service Report).".to_string());
            }
            job_number_present = true;
        }
    } else if stage == "POST JOB" && template_has_header_field(&conn, id, "Job Number") {
        if get_header_field_value(&conn, id, "Job Number").is_none() {
            return Err("Job Number is required for a Post-Job report (take it from the Job Service Report).".to_string());
        }
        job_number_present = true;
    }

    // Backend mirror of the wizard's checks: every Fail needs issue details and a severity.
    let bad_fail: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_report_checklist_results
             WHERE report_id = ?1 AND status = 'Fail'
               AND (COALESCE(TRIM(issue_details), '') = '' OR COALESCE(TRIM(severity), '') = '')",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if bad_fail > 0 {
        return Err(format!("{} failed checklist item(s) are missing issue details or a severity.", bad_fail));
    }
    let unassessed: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM template_checklist_items tci
             JOIN mri_reports r ON r.template_id = tci.template_id
             WHERE r.id = ?1 AND tci.required = 1
               AND NOT EXISTS (SELECT 1 FROM mri_report_checklist_results cr
                               WHERE cr.report_id = r.id AND cr.template_checklist_item_id = tci.id
                                 AND COALESCE(cr.status, '') <> '')",
            [id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if unassessed > 0 {
        return Err(format!("{} required checklist item(s) have not been assessed yet.", unassessed));
    }

    if stage == "PREMOB" || stage == "PRE-JOB" {
        let asset: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT a.id, a.tag_status FROM mri_reports r JOIN assets a ON a.id = r.asset_id WHERE r.id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok();
        if let Some((asset_id, tag)) = asset {
            if matches!(tag.as_deref(), Some("Red") | Some("Yellow")) {
                let valid: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM asset_moc_exemptions
                         WHERE asset_id = ?1 AND status = 'Active'
                           AND date('now', 'localtime') BETWEEN valid_from AND valid_until",
                        [asset_id],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if valid == 0 {
                    return Err("This unit is Red/Yellow-tagged (not ready) and has no valid MOC exemption, so a Pre-Mob or Pre-Job inspection cannot be submitted (Manual 6.1.5). Record the approved exemption in the Asset Registry first.".to_string());
                }
            }
        }
    }

    let now = chrono_now();
    conn.execute(
        "UPDATE mri_reports SET status = 'Submitted', submitted_by = ?1, submitted_date = ?2 WHERE id = ?3",
        rusqlite::params![submitted_by, now, id],
    ).map_err(|e| e.to_string())?;
    if job_number_present {
        let label = if stage == "POST JOB" || !template_has_header_field(&conn, id, "Pre-Mobilization Checklist ID") {
            "Job Number"
        } else {
            "Pre-Mobilization Checklist ID"
        };
        let typed = get_header_field_value(&conn, id, label).unwrap_or_default();
        let cache_size: i64 = conn
            .query_row("SELECT COUNT(*) FROM open_job_numbers", [], |r| r.get(0))
            .unwrap_or(0);
        let known: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM open_job_numbers WHERE UPPER(job_number) = UPPER(?1)",
                [typed.trim()],
                |r| r.get(0),
            )
            .unwrap_or(0);
        // A number that is not on the downloaded list of open jobs is flagged for the
        // supervisor straight away; a listed one still awaits the online check.
        let status = if cache_size > 0 && known == 0 {
            "Not on open-job list - supervisor to check"
        } else {
            "Pending verification"
        };
        conn.execute(
            "UPDATE mri_reports SET job_number_status = ?1 WHERE id = ?2",
            rusqlite::params![status, id],
        )
        .map_err(|e| e.to_string())?;
    }

    // Manual Rev 02: a Critical fault Red-tags the unit (stop-use) as soon as the
    // report is submitted, not only after the review decision.
    let critical_fails: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_report_checklist_results
             WHERE report_id = ?1 AND status = 'Fail' AND severity = 'Critical' AND repaired_on_site = 0",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if critical_fails > 0 {
        let asset_id: Option<i64> = conn
            .query_row("SELECT asset_id FROM mri_reports WHERE id = ?1", [id], |row| row.get(0))
            .ok()
            .flatten();
        if let Some(asset_id) = asset_id {
            set_asset_tag(
                &conn,
                asset_id,
                "Red",
                &format!("Critical fault reported (report #{})", id),
                Some(id),
                &submitted_by,
            )?;
        }
    }
    // Step 33 (8.1): email the Job Supervisor(s), as the last step. Never fails the submit.
    mail::notify_report_submitted(&conn, id, &submitted_by);
    Ok("Report submitted".to_string())
}

// Replaces the cached list of open job numbers / checklist IDs (call after each online
// download of the Job Service Report).
#[tauri::command]
fn set_open_job_numbers(job_numbers: Vec<String>) -> Result<String, String> {
    let conn = get_connection()?;
    let now = chrono_now();
    conn.execute("DELETE FROM open_job_numbers", []).map_err(|e| e.to_string())?;
    let mut n = 0;
    for j in job_numbers.iter().map(|j| j.trim()).filter(|j| !j.is_empty()) {
        conn.execute(
            "INSERT OR REPLACE INTO open_job_numbers (job_number, downloaded_at) VALUES (?1, ?2)",
            rusqlite::params![j, now],
        )
        .map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(format!("{} open job numbers cached", n))
}

#[derive(Serialize, Deserialize)]
struct JobNumberCheck {
    cached: i64,
    known: bool,
}

// Used by the wizard to warn the user while typing: is this number on the cached list?
#[tauri::command]
fn check_job_number(job_number: String) -> Result<JobNumberCheck, String> {
    let conn = get_connection()?;
    let cached: i64 = conn
        .query_row("SELECT COUNT(*) FROM open_job_numbers", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let known: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM open_job_numbers WHERE UPPER(job_number) = UPPER(?1)",
            [job_number.trim()],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(JobNumberCheck { cached, known: known > 0 })
}

// Records the result of the online check against the Job Service Report. A mismatch stays
// visible to the supervisor through get_job_number_flags.
#[tauri::command]
fn set_job_number_verification(report_id: i64, verified: bool) -> Result<String, String> {
    let conn = get_connection()?;
    let status = if verified { "Verified" } else { "Mismatch - supervisor to review" };
    conn.execute(
        "UPDATE mri_reports SET job_number_status = ?1, job_number_checked_at = ?2 WHERE id = ?3",
        rusqlite::params![status, chrono_now(), report_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(status.to_string())
}

#[derive(Serialize, Deserialize)]
struct JobNumberFlag {
    report_id: i64,
    asset_id: Option<i64>,
    job_number_status: String,
}

#[tauri::command]
fn get_job_number_flags() -> Result<Vec<JobNumberFlag>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, asset_id, job_number_status FROM mri_reports
             WHERE job_number_status LIKE 'Mismatch%' OR job_number_status LIKE 'Not on open-job list%'
             ORDER BY id DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(JobNumberFlag { report_id: row.get(0)?, asset_id: row.get(1)?, job_number_status: row.get(2)? })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn set_mri_report_status(id: i64, status: String) -> Result<String, String> {
    let conn = get_connection()?;
    let status = status.trim();
    if !valid_report_status(status) {
        return Err(format!("Invalid status '{}'", status));
    }
    // Submit, endorse, escalate and close each have their own checked command; this generic
    // setter must not be a way around them.
    if status != "Draft" {
        return Err("Use the Submit, Endorse and Close actions to move a report forward; a status cannot be set directly.".to_string());
    }
    let now = chrono_now();
    if status == "Approved" || status == "Rejected" {
        conn.execute(
            "UPDATE mri_reports SET status = ?1, approved_by = 'local user', approved_date = ?2 WHERE id = ?3",
            rusqlite::params![status, now, id],
        ).map_err(|e| e.to_string())?;
    } else {
        conn.execute(
            "UPDATE mri_reports SET status = ?1 WHERE id = ?2",
            rusqlite::params![status, id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok("Report status updated".to_string())
}

#[derive(Serialize, Deserialize)]
struct MriReportHeaderValue {
    id: i64,
    report_id: i64,
    template_header_field_id: i64,
    value: Option<String>,
}

#[tauri::command]
fn get_mri_report_header_values(report_id: i64) -> Result<Vec<MriReportHeaderValue>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, report_id, template_header_field_id, value FROM mri_report_header_values WHERE report_id = ?1"
    ).map_err(|e| e.to_string())?;
    let values = stmt
        .query_map([report_id], |row| {
            Ok(MriReportHeaderValue {
                id: row.get(0)?,
                report_id: row.get(1)?,
                template_header_field_id: row.get(2)?,
                value: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(values)
}

#[tauri::command]
fn set_mri_report_header_value(
    report_id: i64,
    template_header_field_id: i64,
    value: String,
    updated_by: Option<String>,
) -> Result<String, String> {
    let conn = get_connection()?;
    // FB-006 (RFSM): header information, such as Job Operating Hours, stays as the operator
    // submitted it.
    if report_status(&conn, report_id).map_or(false, |s| s != "Draft") {
        return Err("The report details (header) can't be changed after the report is submitted.".to_string());
    }
    // Manual 8.2: records keep the name of the responsible user and a timestamp.
    conn.execute(
        "INSERT INTO mri_report_header_values (report_id, template_header_field_id, value, updated_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(report_id, template_header_field_id) DO UPDATE SET
            value = excluded.value, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        rusqlite::params![report_id, template_header_field_id, value, updated_by, chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    Ok("Header value saved".to_string())
}

// ---- FB-006 (RFSM approved): changes to an MR-I report after it was submitted ----
// Every change made after submission is written to mri_report_edit_log (who, what, before and
// after, when) for the audit trail. The operator who submitted the report is notified of
// changes made by someone else until they open the report.
fn report_status(conn: &Connection, report_id: i64) -> Option<String> {
    conn.query_row("SELECT status FROM mri_reports WHERE id = ?1", [report_id], |r| r.get(0)).ok()
}

fn report_edit_label(conn: &Connection, part: &str, id: i64) -> String {
    let sql = match part {
        "Header" => "SELECT c.label FROM template_header_fields t JOIN header_field_catalog c ON c.id = t.header_field_id WHERE t.id = ?1",
        "Distance" => "SELECT c.label FROM template_mid_fields t JOIN mid_field_catalog c ON c.id = t.mid_field_id WHERE t.id = ?1",
        "Sign-off" => "SELECT c.label FROM template_footer_fields t JOIN footer_field_catalog c ON c.id = t.footer_field_id WHERE t.id = ?1",
        _ => "SELECT cd.description FROM template_checklist_items t JOIN checklist_databank cd ON cd.id = t.checklist_item_id WHERE t.id = ?1",
    };
    conn.query_row(sql, [id], |r| r.get::<_, String>(0))
        .unwrap_or_else(|_| format!("Item #{}", id))
}

#[allow(clippy::too_many_arguments)]
fn log_report_edit(
    conn: &Connection,
    report_id: i64,
    part: &str,
    label: &str,
    field: &str,
    old: Option<&str>,
    new: Option<&str>,
    by: Option<&str>,
) {
    let o = old.map(str::trim).unwrap_or("");
    let n = new.map(str::trim).unwrap_or("");
    if o == n {
        return;
    }
    let by = by.map(str::trim).filter(|s| !s.is_empty());
    let logged = conn.execute(
        "INSERT INTO mri_report_edit_log (report_id, part, item_label, field, old_value, new_value, changed_by, changed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![report_id, part, label, field, o, n, by, chrono_now()],
    );
    // Step 33 (8.8): tell the operator (once per editor per day). Never fails the save.
    if let (Ok(1), Some(editor)) = (logged, by) {
        mail::notify_report_edited(conn, report_id, editor);
    }
}

#[derive(Serialize)]
struct MriReportEdit {
    id: i64,
    report_id: i64,
    part: String,
    item_label: String,
    field: String,
    old_value: Option<String>,
    new_value: Option<String>,
    changed_by: Option<String>,
    changed_at: String,
    seen_by_submitter_at: Option<String>,
}

#[tauri::command]
fn get_mri_report_edit_log(report_id: i64) -> Result<Vec<MriReportEdit>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, report_id, part, item_label, field, old_value, new_value, changed_by, changed_at, seen_by_submitter_at
             FROM mri_report_edit_log WHERE report_id = ?1 ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([report_id], |row| {
            Ok(MriReportEdit {
                id: row.get(0)?,
                report_id: row.get(1)?,
                part: row.get(2)?,
                item_label: row.get(3)?,
                field: row.get(4)?,
                old_value: row.get(5)?,
                new_value: row.get(6)?,
                changed_by: row.get(7)?,
                changed_at: row.get(8)?,
                seen_by_submitter_at: row.get(9)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[derive(Serialize)]
struct MriReportTag {
    /// The tag shown on this report: the unit's tag when the report was closed, or its tag
    /// now while the report is still open.
    tag_status: Option<String>,
    reason: Option<String>,
    /// Unix seconds (text) of the closure the tag is taken at; None = the tag now.
    as_of: Option<String>,
    closed: bool,
    /// The unit's tag now, to show beside an older tag.
    current_tag: Option<String>,
}

/// Equipment status on an MR-I report (Manual 8.1 and 8.2): a closed report keeps the tag the
/// unit had when the report was closed, taken from asset_tag_history, so a later reprint
/// doesn't show a tag that wasn't true at the time. Open reports show the tag now.
#[tauri::command]
fn get_mri_report_tag(report_id: i64) -> Result<MriReportTag, String> {
    let conn = get_connection()?;
    let (asset_id, status, approved): (i64, String, Option<String>) = conn
        .query_row(
            "SELECT asset_id, status, approved_date FROM mri_reports WHERE id = ?1",
            [report_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| e.to_string())?;
    let (current, current_reason): (Option<String>, Option<String>) = conn
        .query_row("SELECT tag_status, tag_reason FROM assets WHERE id = ?1", [asset_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?;
    let closed = status == "Approved";
    let end: Option<i64> = if closed { approved.as_deref().and_then(|s| s.trim().parse::<i64>().ok()) } else { None };
    let Some(end) = end else {
        return Ok(MriReportTag { tag_status: current.clone(), reason: current_reason, as_of: None, closed, current_tag: current });
    };
    // The last change at or before closure; else the tag before the first later change;
    // else the tag has never changed since, so it is the tag now.
    let before: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT tag_status, reason FROM asset_tag_history
             WHERE asset_id = ?1 AND CAST(changed_at AS INTEGER) <= ?2
             ORDER BY CAST(changed_at AS INTEGER) DESC, id DESC LIMIT 1",
            rusqlite::params![asset_id, end],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let (tag, reason) = match before {
        Some((t, r)) => (Some(t), r),
        None => {
            let after: Option<Option<String>> = conn
                .query_row(
                    "SELECT previous_tag_status FROM asset_tag_history
                     WHERE asset_id = ?1 AND CAST(changed_at AS INTEGER) > ?2
                     ORDER BY CAST(changed_at AS INTEGER), id LIMIT 1",
                    rusqlite::params![asset_id, end],
                    |r| r.get(0),
                )
                .ok();
            match after {
                Some(prev) => (prev, None),
                None => (current.clone(), current_reason),
            }
        }
    };
    Ok(MriReportTag { tag_status: tag, reason, as_of: approved, closed, current_tag: current })
}

#[derive(Serialize)]
struct MriReportChangeNotice {
    report_id: i64,
    asset_code: Option<String>,
    changes: i64,
    last_changed_by: Option<String>,
    last_changed_at: String,
}

// Reports the user submitted that someone else changed afterwards, not yet seen by them.
#[tauri::command]
fn get_my_report_change_notices(user_name: String) -> Result<Vec<MriReportChangeNotice>, String> {
    let conn = get_connection()?;
    let name = user_name.trim();
    if name.is_empty() {
        return Ok(vec![]);
    }
    let mut stmt = conn
        .prepare(
            "SELECT l.report_id, a.asset_code, COUNT(*), MAX(l.changed_at),
                    (SELECT x.changed_by FROM mri_report_edit_log x WHERE x.report_id = l.report_id ORDER BY x.id DESC LIMIT 1)
             FROM mri_report_edit_log l
             JOIN mri_reports r ON r.id = l.report_id
             LEFT JOIN assets a ON a.id = r.asset_id
             WHERE r.submitted_by = ?1 AND l.seen_by_submitter_at IS NULL AND COALESCE(l.changed_by, '') <> ?1
             GROUP BY l.report_id, a.asset_code
             ORDER BY MAX(l.changed_at) DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([name], |row| {
            Ok(MriReportChangeNotice {
                report_id: row.get(0)?,
                asset_code: row.get(1)?,
                changes: row.get(2)?,
                last_changed_at: row.get(3)?,
                last_changed_by: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

// Called when the submitter opens the report: the changes listed there count as seen.
#[tauri::command]
fn mark_report_changes_seen(report_id: i64, user_name: String) -> Result<String, String> {
    let conn = get_connection()?;
    let name = user_name.trim();
    conn.execute(
        "UPDATE mri_report_edit_log SET seen_by_submitter_at = ?3
         WHERE report_id = ?1 AND seen_by_submitter_at IS NULL AND COALESCE(changed_by, '') <> ?2
           AND EXISTS (SELECT 1 FROM mri_reports r WHERE r.id = ?1 AND r.submitted_by = ?2)",
        rusqlite::params![report_id, name, chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    Ok("Changes marked as seen".to_string())
}

fn valid_checklist_status(s: &str) -> bool {
    matches!(s, "Pass" | "Fail")
}

fn valid_closure_status(s: &str) -> bool {
    matches!(s, "Pending" | "Closed")
}

#[derive(Serialize, Deserialize)]
struct MriReportChecklistResult {
    id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    status: Option<String>,
    severity: Option<String>,
    issue_details: Option<String>,
    action_taken: Option<String>,
    date_observed: Option<String>,
    closure_status: String,
    // Who/when this item was first saved as Fail -- see the migration comment above and
    // set_mri_report_checklist_result below. reported_by is sent by the frontend on every
    // save (the current user's name) but only actually stamped server-side the first time;
    // reported_at is a server-side timestamp, never client-supplied.
    reported_by: Option<String>,
    reported_at: Option<String>,
    // Figure 4: repaired by the field team and function-tested on site, so closed without
    // reviewer escalation and without a Red tag.
    #[serde(default)]
    repaired_on_site: bool,
}

#[tauri::command]
fn get_mri_report_checklist_results(
    report_id: i64,
) -> Result<Vec<MriReportChecklistResult>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, report_id, template_checklist_item_id, status, severity, issue_details, action_taken, date_observed, closure_status, reported_by, reported_at, repaired_on_site
         FROM mri_report_checklist_results WHERE report_id = ?1"
    ).map_err(|e| e.to_string())?;
    let results = stmt
        .query_map([report_id], |row| {
            Ok(MriReportChecklistResult {
                id: row.get(0)?,
                report_id: row.get(1)?,
                template_checklist_item_id: row.get(2)?,
                status: row.get(3)?,
                severity: row.get(4)?,
                issue_details: row.get(5)?,
                action_taken: row.get(6)?,
                date_observed: row.get(7)?,
                closure_status: row.get(8)?,
                reported_by: row.get(9)?,
                reported_at: row.get(10)?,
                repaired_on_site: row.get::<_, i32>(11)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(results)
}

#[tauri::command]
fn set_mri_report_checklist_result(result: MriReportChecklistResult) -> Result<String, String> {
    let conn = get_connection()?;

    if let Some(s) = &result.status {
        if !s.is_empty() && !valid_checklist_status(s) {
            return Err(format!("Invalid status '{}' — must be Pass or Fail", s));
        }
        // Issue details / action taken are no longer required here — a Fail mark
        // now saves immediately so it's never silently lost, and the Review step
        // validates completeness (issue details, action taken, severity) before
        // the report can be submitted.
    }
    if let Some(sev) = &result.severity {
        if !sev.is_empty() && !valid_severity(sev) {
            return Err(format!(
                "Invalid severity '{}' — must be Minor, Moderate, or Critical (Major / Critical)",
                sev
            ));
        }
    }
    if !valid_closure_status(&result.closure_status) {
        return Err(format!(
            "Invalid closure status '{}' — must be Pending or Closed",
            result.closure_status
        ));
    }

    // A Fail cannot be Closed while its issue details or action taken are blank.
    if result.status.as_deref() == Some("Fail") && result.closure_status == "Closed" {
        if result.issue_details.as_deref().map_or(true, |a| a.trim().is_empty()) {
            return Err("Add issue details before closing this item.".to_string());
        }
        if result.action_taken.as_deref().map_or(true, |a| a.trim().is_empty()) {
            return Err("Add an action taken entry before closing this item.".to_string());
        }
    }

    // Figure 4: only a Fail can be "repaired on site", it needs the action taken written
    // down, and it is closed by the field team right away.
    let mut result = result;
    if result.repaired_on_site {
        if result.status.as_deref() != Some("Fail") {
            result.repaired_on_site = false;
        } else if result.issue_details.as_deref().map_or(true, |a| a.trim().is_empty()) {
            return Err("Add issue details before marking this fault as repaired on site.".to_string());
        } else if result.action_taken.as_deref().map_or(true, |a| a.trim().is_empty()) {
            return Err("Describe the repair in Action Taken before marking this fault as repaired on site (function test performed).".to_string());
        } else {
            result.closure_status = "Closed".to_string();
        }
    }

    // FB-006: the item as it was before this save, for the after-submission audit trail.
    let before: Option<(Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT status, severity, issue_details, action_taken, closure_status FROM mri_report_checklist_results
             WHERE report_id = ?1 AND template_checklist_item_id = ?2",
            rusqlite::params![result.report_id, result.template_checklist_item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok();
    conn.execute(
        "INSERT INTO mri_report_checklist_results (report_id, template_checklist_item_id, status, severity, issue_details, action_taken, date_observed, closure_status, reported_by, reported_at, repaired_on_site)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            CASE WHEN ?3 = 'Fail' THEN ?9 ELSE NULL END,
            CASE WHEN ?3 = 'Fail' THEN datetime('now', 'localtime') ELSE NULL END,
            ?10)
         ON CONFLICT(report_id, template_checklist_item_id) DO UPDATE SET
            status = excluded.status,
            severity = excluded.severity,
            issue_details = excluded.issue_details,
            action_taken = excluded.action_taken,
            date_observed = excluded.date_observed,
            closure_status = excluded.closure_status,
            repaired_on_site = excluded.repaired_on_site,
            reported_by = CASE WHEN reported_by IS NULL AND excluded.status = 'Fail' THEN excluded.reported_by ELSE reported_by END,
            reported_at = CASE WHEN reported_at IS NULL AND excluded.status = 'Fail' THEN excluded.reported_at ELSE reported_at END",
        rusqlite::params![
            result.report_id, result.template_checklist_item_id, result.status, result.severity,
            result.issue_details, result.action_taken, result.date_observed, result.closure_status,
            result.reported_by, result.repaired_on_site as i32
        ],
    ).map_err(|e| e.to_string())?;
    if report_status(&conn, result.report_id).map_or(false, |s| s != "Draft") {
        let label = report_edit_label(&conn, "Checklist", result.template_checklist_item_id);
        let (s0, v0, i0, a0, c0) = before.unwrap_or((None, None, None, None, None));
        let by = result.reported_by.as_deref();
        let rid = result.report_id;
        log_report_edit(&conn, rid, "Checklist", &label, "Result", s0.as_deref(), result.status.as_deref(), by);
        log_report_edit(&conn, rid, "Checklist", &label, "Severity", v0.as_deref(), result.severity.as_deref(), by);
        log_report_edit(&conn, rid, "Checklist", &label, "What's wrong", i0.as_deref(), result.issue_details.as_deref(), by);
        log_report_edit(&conn, rid, "Checklist", &label, "What was done", a0.as_deref(), result.action_taken.as_deref(), by);
        log_report_edit(&conn, rid, "Checklist", &label, "Fixed?", Some(c0.as_deref().unwrap_or("Pending")), Some(result.closure_status.as_str()), by);
    }
    // Audit trail for faults closed on site (who, when, what was done), so a Critical fault
    // closed without review is always traceable.
    if result.repaired_on_site {
        // One row per fault: re-saving the same repair updates it instead of adding another.
        let updated = conn
            .execute(
                "UPDATE mri_onsite_repair_log SET severity = ?3, action_taken = ?4
                 WHERE report_id = ?1 AND template_checklist_item_id = ?2",
                rusqlite::params![
                    result.report_id, result.template_checklist_item_id, result.severity,
                    result.action_taken
                ],
            )
            .map_err(|e| e.to_string())?;
        if updated == 0 {
            conn.execute(
                "INSERT INTO mri_onsite_repair_log (report_id, template_checklist_item_id, severity, action_taken, repaired_by, repaired_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, datetime('now', 'localtime'))",
                rusqlite::params![
                    result.report_id, result.template_checklist_item_id, result.severity,
                    result.action_taken, result.reported_by
                ],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    // A fault repaired on site never goes to a reviewer, so drop any review row that was
    // opened for it before the field team marked it repaired.
    if result.repaired_on_site {
        conn.execute(
            "DELETE FROM mri_fault_approvals
             WHERE report_id = ?1 AND template_checklist_item_id = ?2 AND decision = 'Pending'",
            rusqlite::params![result.report_id, result.template_checklist_item_id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok("Checklist result saved".to_string())
}

// Cross-report history of Fail entries for a checklist item on one asset, used by the
// MR-I report PDF's page 2 to show a "recurring finding" thread: every past occurrence of
// the same checklist_databank item (matched via template_checklist_items.checklist_item_id,
// which stays stable even if different templates/report cycles use different
// template_checklist_item_id rows) across every previous report on the asset, each stamped
// with who reported it and when. exclude_report_id is normally the report currently being
// reviewed, so its own (not-yet-historical) entry isn't double-counted.
#[derive(Serialize, Deserialize)]
struct MriChecklistHistoryEntry {
    report_id: i64,
    checklist_item_id: i64,
    report_date: String,
    issue_details: Option<String>,
    action_taken: Option<String>,
    severity: Option<String>,
    closure_status: String,
    reported_by: Option<String>,
    reported_at: Option<String>,
}

#[tauri::command]
fn get_mri_checklist_history(
    asset_id: i64,
    exclude_report_id: i64,
) -> Result<Vec<MriChecklistHistoryEntry>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT res.report_id, tci.checklist_item_id, r.created_date, res.issue_details, res.action_taken, res.severity, res.closure_status, res.reported_by, res.reported_at
         FROM mri_report_checklist_results res
         JOIN mri_reports r ON r.id = res.report_id
         JOIN template_checklist_items tci ON tci.id = res.template_checklist_item_id
         WHERE r.asset_id = ?1 AND res.status = 'Fail' AND res.report_id != ?2
           AND r.component_id IS (SELECT component_id FROM mri_reports WHERE id = ?2)
         ORDER BY r.created_date ASC, r.id ASC"
    ).map_err(|e| e.to_string())?;
    let entries = stmt
        .query_map(rusqlite::params![asset_id, exclude_report_id], |row| {
            Ok(MriChecklistHistoryEntry {
                report_id: row.get(0)?,
                checklist_item_id: row.get(1)?,
                report_date: row.get(2)?,
                issue_details: row.get(3)?,
                action_taken: row.get(4)?,
                severity: row.get(5)?,
                closure_status: row.get(6)?,
                reported_by: row.get(7)?,
                reported_at: row.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(entries)
}

// Append-only follow-up actions on a checklist item -- see the mri_checklist_action_log
// migration comment above. Rows are only ever inserted, never updated or deleted, so the
// full chain of who-did-what-and-when survives forever, independent of and in addition to
// the original issue_details/action_taken/reported_by/reported_at on the checklist result
// itself.
#[derive(Serialize, Deserialize)]
struct MriChecklistActionEntry {
    id: i64,
    report_id: i64,
    checklist_item_id: i64,
    report_date: String,
    action_text: String,
    recorded_by: Option<String>,
    recorded_at: String,
}

#[tauri::command]
fn add_mri_checklist_action(
    report_id: i64,
    template_checklist_item_id: i64,
    action_text: String,
    recorded_by: Option<String>,
) -> Result<i64, String> {
    if action_text.trim().is_empty() {
        return Err("Action text cannot be empty".to_string());
    }
    let conn = get_connection()?;
    conn.execute(
        "INSERT INTO mri_checklist_action_log (report_id, template_checklist_item_id, action_text, recorded_by, recorded_at)
         VALUES (?1, ?2, ?3, ?4, datetime('now', 'localtime'))",
        rusqlite::params![report_id, template_checklist_item_id, action_text.trim(), recorded_by],
    ).map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

// Every action-log entry recorded so far on this whole report, across every checklist
// item -- used to render each item's live, read-only "already added" list plus its blank
// box to append a new one. Fetched once per report (not once per item) and grouped by
// checklist_item_id on the frontend, same pattern as get_mri_checklist_history.
#[tauri::command]
fn get_mri_checklist_actions(report_id: i64) -> Result<Vec<MriChecklistActionEntry>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT log.id, log.report_id, tci.checklist_item_id, r.created_date, log.action_text, log.recorded_by, log.recorded_at
         FROM mri_checklist_action_log log
         JOIN mri_reports r ON r.id = log.report_id
         JOIN template_checklist_items tci ON tci.id = log.template_checklist_item_id
         WHERE log.report_id = ?1
         ORDER BY log.id ASC"
    ).map_err(|e| e.to_string())?;
    let entries = stmt
        .query_map(rusqlite::params![report_id], |row| {
            Ok(MriChecklistActionEntry {
                id: row.get(0)?,
                report_id: row.get(1)?,
                checklist_item_id: row.get(2)?,
                report_date: row.get(3)?,
                action_text: row.get(4)?,
                recorded_by: row.get(5)?,
                recorded_at: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(entries)
}

// Every action-log entry across every PRIOR report on the asset, for the PDF's
// recurring-finding thread -- mirrors get_mri_checklist_history's own join pattern
// (matched via template_checklist_items.checklist_item_id, the stable id across cycles).
// exclude_report_id is normally the report currently being reviewed, so its own
// (not-yet-historical) entries -- already available via get_mri_checklist_actions --
// aren't double-counted.
#[tauri::command]
fn get_mri_checklist_action_history(
    asset_id: i64,
    exclude_report_id: i64,
) -> Result<Vec<MriChecklistActionEntry>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT log.id, log.report_id, tci.checklist_item_id, r.created_date, log.action_text, log.recorded_by, log.recorded_at
         FROM mri_checklist_action_log log
         JOIN mri_reports r ON r.id = log.report_id
         JOIN template_checklist_items tci ON tci.id = log.template_checklist_item_id
         WHERE r.asset_id = ?1 AND log.report_id != ?2
         ORDER BY log.id ASC"
    ).map_err(|e| e.to_string())?;
    let entries = stmt
        .query_map(rusqlite::params![asset_id, exclude_report_id], |row| {
            Ok(MriChecklistActionEntry {
                id: row.get(0)?,
                report_id: row.get(1)?,
                checklist_item_id: row.get(2)?,
                report_date: row.get(3)?,
                action_text: row.get(4)?,
                recorded_by: row.get(5)?,
                recorded_at: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(entries)
}

fn valid_approval_decision(s: &str) -> bool {
    matches!(
        s,
        "Pending" | "Approved" | "Reclassified" | "Rejected" | "Carryforward"
    )
}

fn valid_review_method(s: &str) -> bool {
    matches!(s, "In-Person" | "Phone")
}

#[derive(Serialize, Deserialize)]
struct MriFaultApproval {
    id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    original_severity: String,
    decision: String,
    new_severity: Option<String>,
    reviewer: Option<String>,
    review_method: Option<String>,
    notes: Option<String>,
    created_date: String,
    updated_date: String,
}

#[tauri::command]
fn get_mri_fault_approvals(report_id: i64) -> Result<Vec<MriFaultApproval>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, report_id, template_checklist_item_id, original_severity, decision, new_severity, reviewer, review_method, notes, created_date, updated_date
         FROM mri_fault_approvals WHERE report_id = ?1"
    ).map_err(|e| e.to_string())?;
    let approvals = stmt
        .query_map([report_id], |row| {
            Ok(MriFaultApproval {
                id: row.get(0)?,
                report_id: row.get(1)?,
                template_checklist_item_id: row.get(2)?,
                original_severity: row.get(3)?,
                decision: row.get(4)?,
                new_severity: row.get(5)?,
                reviewer: row.get(6)?,
                review_method: row.get(7)?,
                notes: row.get(8)?,
                created_date: row.get(9)?,
                updated_date: row.get(10)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(approvals)
}

#[tauri::command]
fn ensure_mri_fault_approval(
    report_id: i64,
    template_checklist_item_id: i64,
    original_severity: String,
) -> Result<String, String> {
    let conn = get_connection()?;
    let sev = original_severity.trim();
    if !matches!(sev, "Moderate" | "Critical") {
        // Minor faults don't require approval — nothing to create.
        return Ok("No approval required for this severity".to_string());
    }
    let now = chrono_now();

    let existing_decision: Option<String> = conn
        .query_row(
            "SELECT decision FROM mri_fault_approvals WHERE report_id = ?1 AND template_checklist_item_id = ?2",
            rusqlite::params![report_id, template_checklist_item_id],
            |row| row.get(0),
        )
        .ok();

    match existing_decision {
        None => {
            conn.execute(
                "INSERT INTO mri_fault_approvals (report_id, template_checklist_item_id, original_severity, decision, created_date, updated_date)
                 VALUES (?1, ?2, ?3, 'Pending', ?4, ?4)",
                rusqlite::params![report_id, template_checklist_item_id, sev, now],
            ).map_err(|e| e.to_string())?;
        }
        Some(decision) if decision == "Pending" => {
            // Still awaiting review — keep the recorded original_severity in sync with
            // whatever severity is currently set on the checklist result.
            conn.execute(
                "UPDATE mri_fault_approvals SET original_severity = ?1, updated_date = ?2 WHERE report_id = ?3 AND template_checklist_item_id = ?4",
                rusqlite::params![sev, now, report_id, template_checklist_item_id],
            ).map_err(|e| e.to_string())?;
        }
        _ => {
            // Already reviewed (Approved/Reclassified/Rejected) — leave the historical record alone.
        }
    }
    Ok("Fault approval ensured".to_string())
}

// The Job Supervisor's endorsement of a Submitted report. This is the ONE action that
// closes a Minor-only report AND escalates any Moderate/Critical faults on it -- fault
// approval records are no longer created immediately at data-entry time (see the removed
// call in ChecklistEntryStep's autoSave); they're created here, at endorsement, so nothing
// reaches the higher-level Pending Approvals queue until the Supervisor has reviewed and
// endorsed the report it came from.
#[tauri::command]
fn endorse_mri_report(
    report_id: i64,
    endorsed_by: String,
    assigned_to_user_id: i64,
) -> Result<String, String> {
    let conn = get_connection()?;
    let endorsed_by = endorsed_by.trim();
    if endorsed_by.is_empty() {
        return Err("Endorsed-by name is required".to_string());
    }
    if assigned_to_user_id <= 0 {
        return Err(
            "Select which Maintenance Supervisor/FSM this is being escalated to.".to_string(),
        );
    }

    let status: String = conn
        .query_row(
            "SELECT status FROM mri_reports WHERE id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if status != "Submitted" {
        return Err(format!(
            "Report must be Submitted before it can be endorsed (current status: {})",
            status
        ));
    }

    let mut stmt = conn
        .prepare(
            "SELECT template_checklist_item_id, severity FROM mri_report_checklist_results
             WHERE report_id = ?1 AND status = 'Fail' AND severity IN ('Moderate', 'Critical') AND repaired_on_site = 0",
        )
        .map_err(|e| e.to_string())?;
    let items: Vec<(i64, String)> = stmt
        .query_map([report_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);

    let now = chrono_now();
    let escalated_count = items.len();
    if escalated_count == 0 {
        return Err(
            "This report has no Moderate/Critical faults to escalate -- use Close & Approve Report instead."
                .to_string(),
        );
    }
    // Table 3 / Figure 1: a Major/Critical fault goes to the FSM / Maintenance Manager,
    // so a report with a Critical fault can only be escalated to someone holding approval
    // authority (never a supervisor who only holds the Moderate review).
    if items.iter().any(|(_, sev)| sev == "Critical")
        && !user_has_permission(&conn, assigned_to_user_id, "mri.approve")
    {
        return Err("This report has a Critical fault: it must be escalated to the FSM / Maintenance Manager.".to_string());
    }
    for (template_checklist_item_id, severity) in &items {
        let existing_decision: Option<String> = conn
            .query_row(
                "SELECT decision FROM mri_fault_approvals WHERE report_id = ?1 AND template_checklist_item_id = ?2",
                rusqlite::params![report_id, template_checklist_item_id],
                |row| row.get(0),
            )
            .ok();
        match existing_decision {
            None => {
                conn.execute(
                    "INSERT INTO mri_fault_approvals (report_id, template_checklist_item_id, original_severity, decision, assigned_to_user_id, created_date, updated_date)
                     VALUES (?1, ?2, ?3, 'Pending', ?4, ?5, ?5)",
                    rusqlite::params![report_id, template_checklist_item_id, severity, assigned_to_user_id, now],
                ).map_err(|e| e.to_string())?;
            }
            Some(decision) if decision == "Pending" => {
                conn.execute(
                    "UPDATE mri_fault_approvals SET original_severity = ?1, assigned_to_user_id = ?2, updated_date = ?3 WHERE report_id = ?4 AND template_checklist_item_id = ?5",
                    rusqlite::params![severity, assigned_to_user_id, now, report_id, template_checklist_item_id],
                ).map_err(|e| e.to_string())?;
            }
            _ => {}
        }
    }

    // Endorsing never closes the report by itself -- it only records the Supervisor's
    // review. A Moderate/Critical report moves to Escalated and stays open until every
    // escalated fault is resolved; a Minor-only (or no-issue) report moves to Endorsed
    // and still needs an explicit Close Report action (see close_mri_report).
    let new_status = if escalated_count > 0 { "Escalated" } else { "Endorsed" };
    conn.execute(
        "UPDATE mri_reports SET status = ?1, approved_by = ?2, approved_date = ?3 WHERE id = ?4",
        rusqlite::params![new_status, endorsed_by, now, report_id],
    )
    .map_err(|e| e.to_string())?;

    // Step 33 (8.2): email the assigned reviewer, as the last step. Never fails the endorsement.
    if escalated_count > 0 {
        mail::notify_report_escalated(&conn, report_id, endorsed_by, assigned_to_user_id, escalated_count);
    }
    if escalated_count > 0 {
        Ok(format!(
            "Report endorsed — {} fault(s) escalated for review. The report stays open until every escalated fault is resolved and someone closes it.",
            escalated_count
        ))
    } else {
        Ok("Report endorsed — no faults required escalation. It still needs to be explicitly closed.".to_string())
    }
}

// When an MR-I report closes, copy its "Distance Travelled Post-Job (KM)" mid-field
// value (if the template includes that field and it was filled in) into the asset's
// KM maintenance triggers, so the running distance shown on the asset-select screen
// stays current. Both the MR-II and MR-III KM triggers are updated -- it's the same
// physical odometer reading regardless of maintenance level. This never blocks report
// closure: any missing field, unfilled value, or unparsable number is silently skipped.
// Looks up one mid-field's value on a report by its catalog label. Returns None if the
// template doesn't include that field, or the field was never filled in (row missing, or
// present but null/blank) -- callers use this to fall through to another field.
fn get_mid_field_value(conn: &Connection, report_id: i64, label: &str) -> Option<String> {
    let result: Result<Option<String>, rusqlite::Error> = conn.query_row(
        "SELECT v.value
         FROM mri_reports r
         JOIN template_mid_fields tmf ON tmf.template_id = r.template_id
         JOIN mid_field_catalog mfc ON mfc.id = tmf.mid_field_id
         JOIN mri_report_mid_values v ON v.report_id = r.id AND v.template_mid_field_id = tmf.id
         WHERE r.id = ?1 AND mfc.label = ?2",
        rusqlite::params![report_id, label],
        |row| row.get(0),
    );
    match result {
        Ok(Some(v)) if !v.trim().is_empty() => Some(v),
        _ => None,
    }
}

// Same lookup as get_mid_field_value, but for a HEADER field (e.g. "Job Operating Hours",
// "Engine Hours (This Report)") instead of a mid field.
fn get_header_field_value(conn: &Connection, report_id: i64, label: &str) -> Option<String> {
    let result: Result<Option<String>, rusqlite::Error> = conn.query_row(
        "SELECT v.value
         FROM mri_reports r
         JOIN template_header_fields thf ON thf.template_id = r.template_id
         JOIN header_field_catalog hfc ON hfc.id = thf.header_field_id
         JOIN mri_report_header_values v ON v.report_id = r.id AND v.template_header_field_id = thf.id
         WHERE r.id = ?1 AND hfc.label = ?2",
        rusqlite::params![report_id, label],
        |row| row.get(0),
    );
    match result {
        Ok(Some(v)) if !v.trim().is_empty() => Some(v),
        _ => None,
    }
}

// Parses a raw stored field value into a finite f64 reading, or None if missing/unparsable --
// used to feed the MR-I history trend chart without blocking on bad/blank data.
fn parse_numeric_reading(raw: Option<String>) -> Option<f64> {
    raw.and_then(|v| v.trim().parse::<f64>().ok()).filter(|n| n.is_finite())
}

// Case-insensitive header-field lookup used only for "Compliance Stage" -- the frontend
// (ReportWizard) matches this field by trimmed/lowercased label rather than an exact string,
// since its catalog casing isn't guaranteed, so this mirrors that instead of reusing the
// exact-match get_header_field_value.
fn get_compliance_stage(conn: &Connection, report_id: i64) -> Option<String> {
    let result: Result<Option<String>, rusqlite::Error> = conn.query_row(
        "SELECT v.value
         FROM mri_reports r
         JOIN template_header_fields thf ON thf.template_id = r.template_id
         JOIN header_field_catalog hfc ON hfc.id = thf.header_field_id
         JOIN mri_report_header_values v ON v.report_id = r.id AND v.template_header_field_id = thf.id
         WHERE r.id = ?1 AND LOWER(TRIM(hfc.label)) = 'compliance stage'",
        [report_id],
        |row| row.get(0),
    );
    match result {
        Ok(Some(v)) if !v.trim().is_empty() => Some(v),
        _ => None,
    }
}

// The human-readable checklist item descriptions for every FAILED item on one report --
// same join used by get_open_prior_issues, but scoped to a single report rather than every
// still-open issue across an asset's history. Returns an empty list (never an error) on any
// lookup problem, since this only feeds a "key issues" readout on the MR-I history timeline.
fn get_key_issues_for_report(conn: &Connection, report_id: i64) -> Vec<String> {
    let mut stmt = match conn.prepare(
        "SELECT cd.description
         FROM mri_report_checklist_results r
         JOIN template_checklist_items tci ON r.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         WHERE r.report_id = ?1 AND r.status = 'Fail'
         ORDER BY r.severity DESC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let result = stmt.query_map([report_id], |row| row.get::<_, Option<String>>(0));
    match result {
        Ok(iter) => iter.filter_map(|r| r.ok().flatten()).collect(),
        Err(_) => Vec::new(),
    }
}

fn sync_km_trigger_from_report(conn: &Connection, report_id: i64) {
    let asset_id: Option<i64> = conn
        .query_row(
            "SELECT asset_id FROM mri_reports WHERE id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .ok();
    let Some(asset_id) = asset_id else { return };

    // Prefer Post-Job (the final odometer reading for the job); fall back to Pre-Job so a
    // dedicated Pre-Job-only report (no Post-Job leg recorded yet) still updates the
    // trigger instead of silently doing nothing.
    let raw_value = get_mid_field_value(conn, report_id, "Distance Travelled Post-Job (KM)")
        .or_else(|| get_mid_field_value(conn, report_id, "Distance Travelled Pre-Job (KM)"));
    let Some(raw_value) = raw_value else { return };

    let km: i64 = match raw_value.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => n.round() as i64,
        _ => return,
    };

    // Cumulative since the last MR-II/MR-III service (or since Reset Running Totals),
    // per the Manual's trigger model (e.g. "250 operating hours") -- each newly approved
    // report ADDS its own leg's distance rather than replacing the running total. A bare
    // SET here was the bug: it made running_value snap to whichever single report was
    // most recently approved instead of accumulating, so totals never added up correctly.
    // Gated on enabled=1 so a disabled trigger's running_value never silently drifts.
    let _ = conn.execute(
        "UPDATE maintenance_triggers SET running_value = running_value + ?1 WHERE asset_id = ?2 AND trigger_type = 'KM' AND enabled = 1",
        rusqlite::params![km, asset_id],
    );
}

// Same idea as sync_km_trigger_from_report, but for triggers sourced from a HEADER field
// (Operating Hours, Engine Hours) instead of a mid field -- Job Operating Hours -> the OH
// trigger, Engine Hours (This Report) -> the EH trigger. Also updates both MR-II and
// MR-III trigger rows for the asset, and is likewise non-blocking on any lookup/parse miss.
fn sync_header_trigger_from_report(conn: &Connection, report_id: i64, header_label: &str, trigger_type: &str) {
    let row: Result<(i64, String), rusqlite::Error> = conn.query_row(
        "SELECT r.asset_id, v.value
         FROM mri_reports r
         JOIN template_header_fields thf ON thf.template_id = r.template_id
         JOIN header_field_catalog hfc ON hfc.id = thf.header_field_id
         JOIN mri_report_header_values v ON v.report_id = r.id AND v.template_header_field_id = thf.id
         WHERE r.id = ?1 AND hfc.label = ?2",
        rusqlite::params![report_id, header_label],
        |row| Ok((row.get(0)?, row.get(1)?)),
    );

    let (asset_id, raw_value) = match row {
        Ok(v) => v,
        Err(_) => return,
    };

    let reading: i64 = match raw_value.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => n.round() as i64,
        _ => return,
    };

    // Same accumulate-not-overwrite fix as sync_km_trigger_from_report -- Job Operating
    // Hours and Engine Hours (This Report) are both per-job deltas (the latter is
    // literally computed as Current - Previous in the frontend), so they must ADD to the
    // running cumulative total, not replace it. Gated on enabled=1 for the same reason.
    let _ = conn.execute(
        "UPDATE maintenance_triggers SET running_value = running_value + ?1 WHERE asset_id = ?2 AND trigger_type = ?3 AND enabled = 1",
        rusqlite::params![reading, asset_id, trigger_type],
    );
}

// RIF (Running-in-foot) has no frontend-computed "delta" field the way Engine Hours does --
// the catalog only has plain "Previous RIF" / "Current RIF" header fields (see
// ReportWizard.tsx: zero RIF-specific logic exists there). So this reads both header values
// for the report directly and computes the delta itself before accumulating, mirroring the
// same accumulate-not-overwrite, enabled=1-gated pattern as the KM/OH/EH syncs above. A
// non-finite or non-positive delta (missing field, bad data, or a report where RIF didn't
// change) is skipped rather than corrupting the running total.
fn sync_rif_trigger_from_report(conn: &Connection, report_id: i64) {
    let get_header_value = |label: &str| -> Option<(i64, String)> {
        conn.query_row(
            "SELECT r.asset_id, v.value
             FROM mri_reports r
             JOIN template_header_fields thf ON thf.template_id = r.template_id
             JOIN header_field_catalog hfc ON hfc.id = thf.header_field_id
             JOIN mri_report_header_values v ON v.report_id = r.id AND v.template_header_field_id = thf.id
             WHERE r.id = ?1 AND hfc.label = ?2",
            rusqlite::params![report_id, label],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
    };

    let Some((asset_id, current_raw)) = get_header_value("Current RIF") else { return };
    let Some((_, previous_raw)) = get_header_value("Previous RIF") else { return };

    let current: f64 = match current_raw.trim().parse() {
        Ok(n) => n,
        _ => return,
    };
    let previous: f64 = match previous_raw.trim().parse() {
        Ok(n) => n,
        _ => return,
    };

    let delta = current - previous;
    if !delta.is_finite() || delta <= 0.0 {
        return;
    }
    let rif: i64 = delta.round() as i64;

    let _ = conn.execute(
        "UPDATE maintenance_triggers SET running_value = running_value + ?1 WHERE asset_id = ?2 AND trigger_type = 'RIF' AND enabled = 1",
        rusqlite::params![rif, asset_id],
    );
}

// CA (Calendar days) is structurally different from every other trigger type -- it accrues
// from elapsed real time, not from a report's data, so it isn't synced at report-approval
// time at all. Instead this recomputes running_value as whole days elapsed since
// last_reset_date, using SQLite's julianday() directly in the UPDATE so the "now" and the
// write happen atomically. Rows with last_reset_date IS NULL (shouldn't normally happen
// post-migration/seed, but defensively) are left alone rather than producing garbage.
// Gated on enabled=1 for the same reason as the other trigger syncs. Call this whenever CA
// freshness matters -- currently: every get_asset_triggers read.
fn sync_ca_triggers(conn: &Connection, asset_id: i64) {
    let _ = conn.execute(
        "UPDATE maintenance_triggers
         SET running_value = CAST(julianday('now') - julianday(last_reset_date) AS INTEGER)
         WHERE asset_id = ?1 AND trigger_type = 'CA' AND enabled = 1 AND last_reset_date IS NOT NULL",
        [asset_id],
    );
}

// KM/OH/EH/RIF running_value is now a cumulative SUM across every Approved report (see
// sync_km_trigger_from_report / sync_header_trigger_from_report / sync_rif_trigger_from_report
// above), not a snapshot of the latest one -- so after a report is deleted, the only correct
// way to keep the total right is to reset it to zero and replay every remaining Approved
// report for the asset, oldest first, through the same sync_* functions used at approval
// time. Re-syncing only the latest remaining report (the old approach) would silently drop
// every earlier report's contribution.
fn recompute_triggers_after_delete(conn: &Connection, asset_id: i64) {
    let _ = conn.execute(
        "UPDATE maintenance_triggers SET running_value = 0 WHERE asset_id = ?1 AND trigger_type IN ('KM', 'OH', 'EH', 'RIF')",
        [asset_id],
    );

    let mut stmt = match conn.prepare(
        "SELECT id FROM mri_reports WHERE asset_id = ?1 AND status = 'Approved' ORDER BY id ASC",
    ) {
        Ok(s) => s,
        Err(_) => return,
    };
    let ids: Vec<i64> = match stmt.query_map([asset_id], |row| row.get(0)) {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(_) => return,
    };

    for id in ids {
        sync_km_trigger_from_report(conn, id);
        sync_header_trigger_from_report(conn, id, "Job Operating Hours", "OH");
        sync_header_trigger_from_report(conn, id, "Engine Hours (This Report)", "EH");
        sync_rif_trigger_from_report(conn, id);
    }
}

// Admin-only deletion of the MOST RECENT MR-I report for an asset, from the Dashboard's
// Asset MR-I History screen. Deliberately distinct from the older, unused delete_mri_report
// (which only deletes the mri_reports row and would orphan child data -- the exact bug the
// purge_mri_reports cleanup above exists to mop up). This mirrors purge_mri_reports' full
// cascading delete for a single report, then recomputes triggers so an Approved report's
// KM/OH/EH contribution is correctly reverted. Restricted server-side to the latest report
// for the asset (mirroring the UI, which only ever shows the button on that entry) so
// deleting an arbitrary historical report -- which would leave a gap in the middle of the
// timeline -- is never possible even if the frontend check were bypassed.
#[tauri::command]
fn delete_last_mri_report(
    report_id: i64,
    user_id: i64,
    moc_reference: String,
    moc_approved_by: String,
) -> Result<String, String> {
    let conn = get_connection()?;
    let deleted_by = mr_delete_authority(&conn, user_id, &moc_reference, &moc_approved_by)?;

    let asset_id: i64 = conn
        .query_row(
            "SELECT asset_id FROM mri_reports WHERE id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .map_err(|_| "Report not found".to_string())?;

    let latest_id: i64 = conn
        .query_row(
            "SELECT MAX(id) FROM mri_reports WHERE asset_id = ?1",
            [asset_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if latest_id != report_id {
        return Err("Only the most recent report for this asset can be deleted.".to_string());
    }
    log_mr_deletion(&conn, report_id, &deleted_by, &moc_reference, &moc_approved_by, "Delete latest report");

    conn.execute(
        "UPDATE mri_fault_approvals SET carried_to_report_id = NULL WHERE carried_to_report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_fault_rectifications WHERE fault_approval_id IN (SELECT id FROM mri_fault_approvals WHERE report_id = ?1)",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM mri_fault_approvals WHERE report_id = ?1", [report_id])
        .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_report_header_values WHERE report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_report_checklist_results WHERE report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_checklist_action_log WHERE report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_report_mid_values WHERE report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_report_footer_values WHERE report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM mri_report_attachments WHERE report_id = ?1",
        [report_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM mri_reports WHERE id = ?1", [report_id])
        .map_err(|e| e.to_string())?;

    recompute_triggers_after_delete(&conn, asset_id);

    Ok("Report deleted".to_string())
}

// One-click path for a Submitted report with no Moderate/Critical faults: the Supervisor
// reviews it (and may unlock/close any pending Minor checklist items in the UI first),
// then this closes and approves it directly -- no separate Endorsed status needed. If the
// report actually has escalatable faults, this errors and tells the caller to use Endorse
// Report instead, since escalation must go through the Pending Approvals workflow.
#[tauri::command]
fn review_and_close_mri_report(report_id: i64, closed_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    let closed_by = closed_by.trim();
    if closed_by.is_empty() {
        return Err("Closed-by name is required".to_string());
    }

    let status: String = conn
        .query_row(
            "SELECT status FROM mri_reports WHERE id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if status != "Submitted" {
        return Err(format!(
            "Report must be Submitted before it can be reviewed and closed (current status: {})",
            status
        ));
    }

    let escalation_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_report_checklist_results WHERE report_id = ?1 AND status = 'Fail' AND severity IN ('Moderate', 'Critical') AND repaired_on_site = 0",
            [report_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if escalation_count > 0 {
        return Err(format!(
            "This report has {} Moderate/Critical fault(s) -- use Endorse Report to escalate them instead.",
            escalation_count
        ));
    }

    let now = chrono_now();
    conn.execute(
        "UPDATE mri_reports SET status = 'Approved', approved_by = ?1, approved_date = ?2 WHERE id = ?3",
        rusqlite::params![closed_by, now, report_id],
    )
    .map_err(|e| e.to_string())?;
    sync_km_trigger_from_report(&conn, report_id);
    sync_header_trigger_from_report(&conn, report_id, "Job Operating Hours", "OH");
    sync_header_trigger_from_report(&conn, report_id, "Engine Hours (This Report)", "EH");
    sync_rif_trigger_from_report(&conn, report_id);
    // Step 33 (8.7): email the operator who submitted it. Never fails the closure.
    mail::notify_report_closed(&conn, report_id, closed_by);
    Ok("Report reviewed and closed".to_string())
}

// Explicit closure step — deliberately separate from endorse_mri_report so nothing
// closes automatically. Valid from 'Endorsed' (Minor-only, already reviewed) directly,
// or from 'Escalated' once every fault on the report has been reviewed (decision no
// longer 'Pending') and any phoned-in decision has been confirmed. Manual Figure 1: when a
// Major/Critical fault stays Critical "the report shall be closed and the equipment shall be
// Red-Tagged" -- so the report does NOT wait for the repair; the unit stays Red and the
// repair continues in the Rectification Queue until it is verified.
#[tauri::command]
fn close_mri_report(report_id: i64, closed_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    let closed_by = closed_by.trim();
    if closed_by.is_empty() {
        return Err("Closed-by name is required".to_string());
    }

    let status: String = conn
        .query_row(
            "SELECT status FROM mri_reports WHERE id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if status == "Escalated" {
        let still_open: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mri_fault_approvals fa
                 WHERE fa.report_id = ?1
                   AND (fa.decision = 'Pending' OR fa.provisional_status = 'Provisional')",
                [report_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if still_open > 0 {
            return Err(format!(
                "{} escalated fault(s) on this report are still awaiting a review decision or confirmation — a phoned-in decision must be confirmed by the real authority before the report can be closed.",
                still_open
            ));
        }
    } else if status != "Endorsed" {
        return Err(format!(
            "Report must be Endorsed, or Escalated with everything resolved, before it can be closed (current status: {})",
            status
        ));
    }

    // Table 3: the FSM / Maintenance Manager "shall be informed" of every Moderate
    // decision. The notice is raised when the decision is saved (it appears in the named
    // person's acknowledgment queue); closing the report does not wait for it, so an
    // unavailable manager can never hold a report open.

    let now = chrono_now();
    conn.execute(
        "UPDATE mri_reports SET status = 'Approved', approved_by = ?1, approved_date = ?2 WHERE id = ?3",
        rusqlite::params![closed_by, now, report_id],
    )
    .map_err(|e| e.to_string())?;
    sync_km_trigger_from_report(&conn, report_id);
    sync_header_trigger_from_report(&conn, report_id, "Job Operating Hours", "OH");
    sync_header_trigger_from_report(&conn, report_id, "Engine Hours (This Report)", "EH");
    sync_rif_trigger_from_report(&conn, report_id);
    // Step 33 (8.7): email the operator who submitted it. Never fails the closure.
    mail::notify_report_closed(&conn, report_id, closed_by);

    Ok("Report closed".to_string())
}

// None = unrestricted (Administrator, or the user has zero country rows assigned).
// Some(list) = restricted to exactly those countries.
fn user_country_restriction(conn: &Connection, user_id: i64) -> Result<Option<Vec<String>>, String> {
    let role: String = conn
        .query_row("SELECT role FROM app_users WHERE id = ?1", [user_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if role == "Administrator" {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare("SELECT country FROM user_country_access WHERE user_id = ?1")
        .map_err(|e| e.to_string())?;
    let countries: Vec<String> = stmt
        .query_map([user_id], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if countries.is_empty() {
        Ok(None)
    } else {
        Ok(Some(countries))
    }
}

#[derive(Serialize, Deserialize)]
struct ReportNeedingActionRow {
    id: i64,
    status: String,
    asset_code: Option<String>,
    asset_description: Option<String>,
    submitted_by: Option<String>,
    submitted_date: Option<String>,
    issue_count: i64,
}

// Everything currently needing a Supervisor's attention: Submitted (awaiting endorsement),
// Endorsed (Minor-only, reviewed but not yet closed), and Escalated reports whose faults
// have all been resolved (ready to close). Still-open Escalated reports are deliberately
// excluded -- they're tracked in the Pending Approvals / Rectification queues instead.
#[tauri::command]
fn get_reports_needing_supervisor_action(viewer_user_id: i64) -> Result<Vec<ReportNeedingActionRow>, String> {
    let conn = get_connection()?;
    let restriction = user_country_restriction(&conn, viewer_user_id)?;
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.status, a.asset_code, a.asset_description, r.submitted_by, r.submitted_date,
                    (SELECT COUNT(*) FROM mri_report_checklist_results WHERE report_id = r.id AND status = 'Fail') AS issue_count,
                    a.country
             FROM mri_reports r
             JOIN assets a ON a.id = r.asset_id
             WHERE r.status = 'Submitted'
                OR r.status = 'Endorsed'
                OR (r.status = 'Escalated' AND NOT EXISTS (
                    SELECT 1 FROM mri_fault_approvals fa
                    WHERE fa.report_id = r.id
                      AND fa.decision = 'Pending'
                ))
             ORDER BY r.submitted_date ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<ReportNeedingActionRow> = stmt
        .query_map([], |row| {
            let country: Option<String> = row.get(7)?;
            Ok((
                ReportNeedingActionRow {
                    id: row.get(0)?,
                    status: row.get(1)?,
                    asset_code: row.get(2)?,
                    asset_description: row.get(3)?,
                    submitted_by: row.get(4)?,
                    submitted_date: row.get(5)?,
                    issue_count: row.get(6)?,
                },
                country,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, country)| match &restriction {
            None => true,
            Some(allowed) => country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c)),
        })
        .map(|(row, _)| row)
        .collect();
    Ok(rows)
}

// An Operator's (or anyone's) own submitted reports that aren't finished yet -- lets them
// track "did my report get reviewed/escalated/closed" without needing any review permission
// themselves. No country filtering here: whatever they were able to submit is already
// theirs to see the status of. Deliberately excludes Draft: a report that hasn't been
// submitted yet hasn't been handed to anyone, so it isn't "open" in the sense this tracks
// and must not trip the Attention Required badge.
#[tauri::command]
fn get_my_open_mri_reports(submitted_by: String) -> Result<Vec<ReportNeedingActionRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.status, a.asset_code, a.asset_description, r.submitted_by, r.submitted_date,
                    (SELECT COUNT(*) FROM mri_report_checklist_results WHERE report_id = r.id AND status = 'Fail') AS issue_count
             FROM mri_reports r
             JOIN assets a ON a.id = r.asset_id
             WHERE r.submitted_by = ?1 AND r.status NOT IN ('Approved', 'Draft')
             ORDER BY r.submitted_date DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<ReportNeedingActionRow> = stmt
        .query_map([submitted_by], |row| {
            Ok(ReportNeedingActionRow {
                id: row.get(0)?,
                status: row.get(1)?,
                asset_code: row.get(2)?,
                asset_description: row.get(3)?,
                submitted_by: row.get(4)?,
                submitted_date: row.get(5)?,
                issue_count: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct PendingFaultApprovalRow {
    id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    original_severity: String,
    created_date: String,
    asset_code: Option<String>,
    checklist_description: Option<String>,
    issue_details: Option<String>,
    action_taken: Option<String>,
    country: Option<String>,
    // Named reviewer for this stage (None = open to everyone holding the role).
    assigned_to_user_id: Option<i64>,
    assigned_to_name: Option<String>,
    // True when the viewer may record a decision on this fault; false = read-only view.
    can_act: bool,
    last_reminder_by: Option<String>,
    last_reminder_at: Option<String>,
}

// Role permissions plus per-user overrides, for use where a connection is already held.
/// The Administrator (Tier 0) has every permission, with no restriction (Jess, 24 Nov 2026).
/// It is still not offered as a named reviewer or assignee (get_assignable_mri_reviewers).
/// Its deletions and changes are kept in the existing logs; LOG-1 adds a full activity log.
const ADMIN_ROLE: &str = "Administrator";
fn is_administrator(conn: &rusqlite::Connection, user_id: i64) -> bool {
    conn.query_row("SELECT role FROM app_users WHERE id = ?1", [user_id], |r| r.get::<_, String>(0))
        .map(|r| r == ADMIN_ROLE)
        .unwrap_or(false)
}
/// Gives the Administrator role every permission in the catalogue and drops any "deny" switch
/// set on an Administrator user. Runs at every start, so new permissions are included too.
fn grant_administrator_everything(conn: &Connection) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO role_permissions (role, permission_code) SELECT 'Administrator', code FROM permissions",
        [],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM user_permission_overrides WHERE granted = 0 AND user_id IN (SELECT id FROM app_users WHERE role = 'Administrator')",
        [],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn user_has_permission(conn: &rusqlite::Connection, user_id: i64, code: &str) -> bool {
    let role: Option<String> = conn
        .query_row("SELECT role FROM app_users WHERE id = ?1", [user_id], |row| row.get(0))
        .ok();
    let Some(role) = role else { return false };
    if role == ADMIN_ROLE {
        return true;
    }
    let override_granted: Option<bool> = conn
        .query_row(
            "SELECT granted FROM user_permission_overrides WHERE user_id = ?1 AND permission_code = ?2",
            rusqlite::params![user_id, code],
            |row| Ok(row.get::<_, i32>(0)? != 0),
        )
        .ok();
    if let Some(g) = override_granted {
        return g;
    }
    conn.query_row(
        "SELECT 1 FROM role_permissions WHERE role = ?1 AND permission_code = ?2",
        rusqlite::params![role, code],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

// Append-only audit trail of every reviewer action on a fault (Manual 8.2: records keep
// the user name and timestamp).
fn log_fault_decision(
    conn: &rusqlite::Connection,
    fault_approval_id: i64,
    report_id: i64,
    action: &str,
    from_severity: &str,
    to_severity: Option<&str>,
    reviewer: &str,
    review_method: &str,
    notes: Option<&str>,
    recorded_by: &str,
    is_provisional: bool,
    next_user_id: Option<i64>,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO mri_fault_decision_log
            (fault_approval_id, report_id, action, from_severity, to_severity, reviewer, review_method, notes, recorded_by, is_provisional, next_user_id, logged_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        rusqlite::params![
            fault_approval_id,
            report_id,
            action,
            from_severity,
            to_severity,
            reviewer,
            review_method,
            notes,
            recorded_by,
            if is_provisional { 1 } else { 0 },
            next_user_id,
            chrono_now()
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn get_pending_mri_fault_approvals(viewer_user_id: i64) -> Result<Vec<PendingFaultApprovalRow>, String> {
    let conn = get_connection()?;
    let restriction = user_country_restriction(&conn, viewer_user_id)?;
    let has_approve = user_has_permission(&conn, viewer_user_id, "mri.approve");
    let has_provisional = user_has_permission(&conn, viewer_user_id, "mri.record_provisional");
    let is_admin = is_administrator(&conn, viewer_user_id);
    let mut stmt = conn.prepare(
        "SELECT fa.id, fa.report_id, fa.template_checklist_item_id, fa.original_severity, fa.created_date,
                a.asset_code, cd.description, r.issue_details, r.action_taken, a.country,
                fa.assigned_to_user_id, au.name,
                (SELECT rem.sent_by_name FROM mri_fault_reminders rem WHERE rem.fault_approval_id = fa.id ORDER BY rem.id DESC LIMIT 1),
                (SELECT rem.sent_at FROM mri_fault_reminders rem WHERE rem.fault_approval_id = fa.id ORDER BY rem.id DESC LIMIT 1)
         FROM mri_fault_approvals fa
         JOIN mri_reports rep ON fa.report_id = rep.id
         LEFT JOIN assets a ON rep.asset_id = a.id
         LEFT JOIN app_users au ON au.id = fa.assigned_to_user_id
         LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         LEFT JOIN mri_report_checklist_results r ON r.report_id = fa.report_id AND r.template_checklist_item_id = fa.template_checklist_item_id
         WHERE fa.decision = 'Pending'
         ORDER BY fa.created_date DESC"
    ).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let country: Option<String> = row.get(9)?;
            Ok((
                PendingFaultApprovalRow {
                    id: row.get(0)?,
                    report_id: row.get(1)?,
                    template_checklist_item_id: row.get(2)?,
                    original_severity: row.get(3)?,
                    created_date: row.get(4)?,
                    asset_code: row.get(5)?,
                    checklist_description: row.get(6)?,
                    issue_details: row.get(7)?,
                    action_taken: row.get(8)?,
                    country: country.clone(),
                    assigned_to_user_id: row.get(10)?,
                    assigned_to_name: row.get(11)?,
                    can_act: false,
                    last_reminder_by: row.get(12)?,
                    last_reminder_at: row.get(13)?,
                },
                country,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for (mut row, country) in rows {
        let allowed = match &restriction {
            None => true,
            Some(a) => country.as_deref().map_or(false, |c| a.iter().any(|x| x == c)),
        };
        if !allowed {
            continue;
        }
        let unassigned = row.assigned_to_user_id.is_none();
        let mine = row.assigned_to_user_id == Some(viewer_user_id);
        // Managers/administrators (mri.approve) and the phone-relay recorder see every
        // fault; everyone else only sees open faults and the ones named to them.
        if !(has_approve || has_provisional || unassigned || mine) {
            continue;
        }
        row.can_act = is_admin || unassigned || mine || (has_provisional && !has_approve);
        out.push(row);
    }
    Ok(out)
}

// A manager or administrator nudges the named reviewer about a fault still waiting.
#[tauri::command]
fn send_fault_reminder(approval_id: i64, sent_by_user_id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    if !user_has_permission(&conn, sent_by_user_id, "mri.approve") {
        return Err("Only a manager or administrator can send a reminder".to_string());
    }
    let sender_name: String = conn
        .query_row("SELECT name FROM app_users WHERE id = ?1", [sent_by_user_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let pending: bool = conn
        .query_row(
            "SELECT 1 FROM mri_fault_approvals WHERE id = ?1 AND decision = 'Pending'",
            [approval_id],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !pending {
        return Err("This fault is no longer pending".to_string());
    }
    conn.execute(
        "INSERT INTO mri_fault_reminders (fault_approval_id, sent_by_user_id, sent_by_name, sent_at) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![approval_id, sent_by_user_id, sender_name, chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    // Step 33 (8.4): email the reviewer, Cc the sender. Never fails the reminder.
    mail::notify_fault_reminder(&conn, conn.last_insert_rowid(), &sender_name);
    Ok("Reminder sent".to_string())
}

#[derive(Serialize, Deserialize)]
struct FaultDecisionLogRow {
    id: i64,
    fault_approval_id: i64,
    action: String,
    from_severity: String,
    to_severity: Option<String>,
    reviewer: String,
    review_method: String,
    notes: Option<String>,
    recorded_by: String,
    is_provisional: bool,
    logged_at: String,
}

#[tauri::command]
fn get_mri_fault_decision_log(report_id: i64) -> Result<Vec<FaultDecisionLogRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, fault_approval_id, action, from_severity, to_severity, reviewer, review_method, notes, recorded_by, is_provisional, logged_at
             FROM mri_fault_decision_log WHERE report_id = ?1 ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([report_id], |row| {
            Ok(FaultDecisionLogRow {
                id: row.get(0)?,
                fault_approval_id: row.get(1)?,
                action: row.get(2)?,
                from_severity: row.get(3)?,
                to_severity: row.get(4)?,
                reviewer: row.get(5)?,
                review_method: row.get(6)?,
                notes: row.get(7)?,
                recorded_by: row.get(8)?,
                is_provisional: row.get::<_, i32>(9)? != 0,
                logged_at: row.get(10)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct CarriedForwardFaultRow {
    id: i64,
    original_report_id: i64,
    checklist_description: Option<String>,
    original_severity: String,
    notes: Option<String>,
    created_date: String,
}

// Faults inherited INTO this report from an earlier cycle on the same asset (see the
// carried_to_report_id link set by create_mri_report). Surfaced as a banner so whoever
// is doing this inspection knows they're picking up an open issue, not starting fresh.
#[tauri::command]
fn get_carried_forward_faults(report_id: i64) -> Result<Vec<CarriedForwardFaultRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT fa.id, fa.report_id, cd.description, fa.original_severity, fa.notes, fa.created_date
         FROM mri_fault_approvals fa
         LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         WHERE fa.carried_to_report_id = ?1
         ORDER BY fa.created_date DESC"
    ).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([report_id], |row| {
            Ok(CarriedForwardFaultRow {
                id: row.get(0)?,
                original_report_id: row.get(1)?,
                checklist_description: row.get(2)?,
                original_severity: row.get(3)?,
                notes: row.get(4)?,
                created_date: row.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct ProvisionalFaultApprovalRow {
    id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    original_severity: String,
    decision: String,
    new_severity: Option<String>,
    reviewer: Option<String>,
    review_method: Option<String>,
    recorded_by: Option<String>,
    created_date: String,
    asset_code: Option<String>,
    checklist_description: Option<String>,
}

// Cross-report queue of phoned-in decisions still awaiting the real authority's
// confirmation. Deliberately not filtered by fa.decision — a Provisional entry keeps
// that status regardless of what the decision ended up being (Approved/Reclassified/
// Rejected/Carryforward), since confirmation is about the paper trail, not the outcome.
#[tauri::command]
fn get_provisional_mri_fault_approvals(viewer_user_id: i64) -> Result<Vec<ProvisionalFaultApprovalRow>, String> {
    let conn = get_connection()?;
    let restriction = user_country_restriction(&conn, viewer_user_id)?;
    let mut stmt = conn.prepare(
        "SELECT fa.id, fa.report_id, fa.template_checklist_item_id, fa.original_severity, fa.decision, fa.new_severity,
                fa.reviewer, fa.review_method, fa.recorded_by, fa.created_date,
                a.asset_code, cd.description, a.country
         FROM mri_fault_approvals fa
         JOIN mri_reports rep ON fa.report_id = rep.id
         LEFT JOIN assets a ON rep.asset_id = a.id
         LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         WHERE fa.provisional_status = 'Provisional'
         ORDER BY fa.created_date DESC"
    ).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let country: Option<String> = row.get(12)?;
            Ok((
                ProvisionalFaultApprovalRow {
                    id: row.get(0)?,
                    report_id: row.get(1)?,
                    template_checklist_item_id: row.get(2)?,
                    original_severity: row.get(3)?,
                    decision: row.get(4)?,
                    new_severity: row.get(5)?,
                    reviewer: row.get(6)?,
                    review_method: row.get(7)?,
                    recorded_by: row.get(8)?,
                    created_date: row.get(9)?,
                    asset_code: row.get(10)?,
                    checklist_description: row.get(11)?,
                },
                country,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, country): &(ProvisionalFaultApprovalRow, Option<String>)| match &restriction {
            None => true,
            Some(allowed) => country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c)),
        })
        .map(|(row, _)| row)
        .collect();
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct PendingFaultAcknowledgmentRow {
    id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    original_severity: String,
    decision: String,
    new_severity: Option<String>,
    reviewer: Option<String>,
    review_method: Option<String>,
    notes: Option<String>,
    updated_date: String,
    asset_code: Option<String>,
    checklist_description: Option<String>,
}

// Per the Faults Severity Classification doc's Moderate row: "the respective Maintenance
// Manager or Field Service Manager (FSM) shall be informed" whenever a Moderate fault is
// reviewed. Surfaces every reviewed-but-not-yet-acknowledged Moderate decision. Country-
// scoped like the other review queues. Gated client-side on mri.acknowledge_critical
// (Maintenance Manager/FSM + Administrator).
#[derive(Serialize, Deserialize)]
struct AssignableUserRow {
    id: i64,
    name: String,
    role: String,
}

// Lists active users eligible to be the NAMED recipient of an escalation: holds at least
// one of the given permission codes (role grant or an explicit user override), and --
// unless they're an Administrator or simply unrestricted -- is allowed to see the given
// country. Used to populate the "assign to" / "inform" pickers at every escalation point,
// so the preparer/reviewer always names a real person rather than broadcasting to a role.
#[tauri::command]
fn get_assignable_mri_reviewers(
    permission_codes: Vec<String>,
    country: Option<String>,
) -> Result<Vec<AssignableUserRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, name, role FROM app_users WHERE active = 1 ORDER BY name")
        .map_err(|e| e.to_string())?;
    let users: Vec<(i64, String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);

    let mut result = Vec::new();
    for (id, name, role) in users {
        // The Administrator is an IT role, not a review authority (Table 4): never listed.
        if role == "Administrator" {
            continue;
        }
        let mut has_perm = false;
        for code in &permission_codes {
            let has_role_perm: bool = conn
                .query_row(
                    "SELECT 1 FROM role_permissions WHERE role = ?1 AND permission_code = ?2",
                    rusqlite::params![role, code],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            let override_granted: Option<bool> = conn
                .query_row(
                    "SELECT granted FROM user_permission_overrides WHERE user_id = ?1 AND permission_code = ?2",
                    rusqlite::params![id, code],
                    |row| Ok(row.get::<_, i32>(0)? != 0),
                )
                .ok();
            let grants_this_code = match override_granted {
                Some(granted) => granted,
                None => has_role_perm,
            };
            if grants_this_code {
                has_perm = true;
                break;
            }
        }
        if !has_perm {
            continue;
        }

        if role != "Administrator" {
            if let Some(ref c) = country {
                if let Some(allowed) = user_country_restriction(&conn, id)? {
                    if !allowed.iter().any(|a| a == c) {
                        continue;
                    }
                }
            }
        }

        result.push(AssignableUserRow { id, name, role });
    }
    Ok(result)
}

#[tauri::command]
fn get_mri_fault_decisions_pending_acknowledgment(viewer_user_id: i64) -> Result<Vec<PendingFaultAcknowledgmentRow>, String> {
    let conn = get_connection()?;
    let is_admin = is_administrator(&conn, viewer_user_id) as i64;
    let restriction = user_country_restriction(&conn, viewer_user_id)?;
    let mut stmt = conn.prepare(
        "SELECT fa.id, fa.report_id, fa.template_checklist_item_id, fa.original_severity, fa.decision, fa.new_severity,
                fa.reviewer, fa.review_method, fa.notes, fa.updated_date,
                a.asset_code, cd.description, a.country
         FROM mri_fault_approvals fa
         JOIN mri_reports rep ON fa.report_id = rep.id
         LEFT JOIN assets a ON rep.asset_id = a.id
         LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         WHERE fa.original_severity = 'Moderate'
           AND fa.decision IN ('Approved', 'Reclassified', 'Rejected')
           AND fa.acknowledged_by IS NULL
           AND (fa.acknowledgment_assigned_to_user_id IS NULL OR fa.acknowledgment_assigned_to_user_id = ?1 OR ?2 = 1)
         ORDER BY fa.updated_date DESC"
    ).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![viewer_user_id, is_admin], |row| {
            let country: Option<String> = row.get(12)?;
            Ok((
                PendingFaultAcknowledgmentRow {
                    id: row.get(0)?,
                    report_id: row.get(1)?,
                    template_checklist_item_id: row.get(2)?,
                    original_severity: row.get(3)?,
                    decision: row.get(4)?,
                    new_severity: row.get(5)?,
                    reviewer: row.get(6)?,
                    review_method: row.get(7)?,
                    notes: row.get(8)?,
                    updated_date: row.get(9)?,
                    asset_code: row.get(10)?,
                    checklist_description: row.get(11)?,
                },
                country,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, country): &(PendingFaultAcknowledgmentRow, Option<String>)| match &restriction {
            None => true,
            Some(allowed) => country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c)),
        })
        .map(|(row, _)| row)
        .collect();
    Ok(rows)
}

// Marks a reviewed Moderate decision as informed. Deliberately separate from the decision
// itself (set_mri_fault_approval_decision) so "who reviewed it" and "who was informed" are
// always two distinct, independently-timestamped facts, same pattern as confirm_provisional.
#[tauri::command]
fn acknowledge_mri_fault_decision(id: i64, acknowledged_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    let acknowledged_by = acknowledged_by.trim();
    if acknowledged_by.is_empty() {
        return Err("Acknowledged-by name is required".to_string());
    }
    let now = chrono_now();
    let rows_affected = conn.execute(
        "UPDATE mri_fault_approvals SET acknowledged_by = ?1, acknowledged_date = ?2
         WHERE id = ?3 AND original_severity = 'Moderate' AND decision IN ('Approved','Reclassified','Rejected') AND acknowledged_by IS NULL",
        rusqlite::params![acknowledged_by, now, id],
    ).map_err(|e| e.to_string())?;
    if rows_affected == 0 {
        return Err("Entry not found or already acknowledged".to_string());
    }
    Ok("Decision acknowledged".to_string())
}

#[tauri::command]
fn set_mri_fault_approval_decision(
    id: i64,
    decision: String,
    new_severity: Option<String>,
    reviewer: String,
    review_method: String,
    notes: Option<String>,
    recorded_by: String,
    is_provisional: bool,
    next_reviewer_user_id: Option<i64>,
    acknowledgment_assigned_to_user_id: Option<i64>,
    rectifier_user_id: Option<i64>,
) -> Result<String, String> {
    let conn = get_connection()?;
    let decision = decision.trim();
    if !valid_approval_decision(decision) {
        return Err(format!(
            "Invalid decision '{}' — must be Pending, Approved, Reclassified, Rejected, or Carryforward",
            decision
        ));
    }
    let review_method = review_method.trim();
    if !valid_review_method(review_method) {
        return Err(format!(
            "Invalid review method '{}' — must be In-Person or Phone",
            review_method
        ));
    }
    let reviewer = reviewer.trim();
    if reviewer.is_empty() {
        return Err("Reviewer name is required".to_string());
    }
    let recorded_by = recorded_by.trim();
    if recorded_by.is_empty() {
        return Err("Recorded-by name is required".to_string());
    }
    if decision == "Reclassified" {
        match &new_severity {
            Some(sev) if valid_severity(sev) => {}
            _ => return Err("A valid new severity is required when reclassifying".to_string()),
        }
    }

    let (report_id, template_checklist_item_id, original_severity): (i64, i64, String) = conn
        .query_row(
            "SELECT report_id, template_checklist_item_id, original_severity FROM mri_fault_approvals WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|e| e.to_string())?;

    // Figure 4 carries forward Minor/Moderate faults only; a Critical fault is never
    // deferred, and Table 3 only lets the FSM lower it to Moderate (not straight to Minor).
    // Raising a Moderate fault to Critical hands it to Critical review authority.
    if decision == "Reclassified"
        && original_severity == "Moderate"
        && new_severity.as_deref() == Some("Critical")
    {
        if let Some(next) = next_reviewer_user_id {
            if !user_has_permission(&conn, next, "mri.approve") {
                return Err("A fault raised to Critical must be passed to the FSM / Maintenance Manager.".to_string());
            }
        }
    }
    if decision == "Carryforward" && original_severity == "Critical" {
        return Err("A Critical fault cannot be carried forward; approve it (stays Red until repaired) or lower it to Moderate.".to_string());
    }
    if decision == "Reclassified" && original_severity == "Critical" && new_severity.as_deref() == Some("Minor") {
        return Err("A Critical fault can only be lowered to Moderate, not straight to Minor (Table 3).".to_string());
    }

    let now = chrono_now();
    let provisional_status: Option<&str> = if is_provisional {
        Some("Provisional")
    } else {
        None
    };

    // Escalation: a Moderate fault reclassified UP to Critical doesn't close anything — it
    // re-opens this same row as Pending under Critical review authority instead.
    if decision == "Reclassified"
        && original_severity == "Moderate"
        && new_severity.as_deref() == Some("Critical")
    {
        conn.execute(
            "UPDATE mri_fault_approvals SET
                original_severity = 'Critical',
                decision = 'Pending',
                new_severity = NULL,
                reviewer = ?1,
                review_method = ?2,
                notes = ?3,
                recorded_by = ?4,
                provisional_status = ?5,
                confirmed_by = NULL,
                confirmed_date = NULL,
                updated_date = ?6
             WHERE id = ?7",
            rusqlite::params![
                reviewer,
                review_method,
                notes,
                recorded_by,
                provisional_status,
                now,
                id
            ],
        )
        .map_err(|e| e.to_string())?;
        // The Critical stage goes to the named next reviewer (or back to anyone holding the
        // role when none is named).
        conn.execute(
            "UPDATE mri_fault_approvals SET assigned_to_user_id = ?1 WHERE id = ?2",
            rusqlite::params![next_reviewer_user_id, id],
        )
        .map_err(|e| e.to_string())?;
        log_fault_decision(
            &conn, id, report_id, "Escalated", &original_severity, Some("Critical"),
            reviewer, review_method, notes.as_deref(), &recorded_by, is_provisional, next_reviewer_user_id,
        )?;
        // Table 3: a Critical fault means use stops and the unit is Red-Tagged, so the unit
        // turns Red as soon as the reviewer raises the fault to Critical.
        refresh_asset_tag_for_report(&conn, report_id, &recorded_by)?;
        return Ok("Fault escalated to Critical review".to_string());
    }

    if decision == "Carryforward" {
        conn.execute(
            "UPDATE mri_fault_approvals SET
                decision = 'Carryforward',
                reviewer = ?1,
                review_method = ?2,
                notes = ?3,
                recorded_by = ?4,
                provisional_status = ?5,
                updated_date = ?6
             WHERE id = ?7",
            rusqlite::params![
                reviewer,
                review_method,
                notes,
                recorded_by,
                provisional_status,
                now,
                id
            ],
        )
        .map_err(|e| e.to_string())?;

        // Per the severity doc, a Critical fault requires the equipment to immediately
        // stop use and be Red-Tagged regardless of outcome. Carryforward defers the
        // review to the next cycle but must not leave a Critical fault untagged in the
        // meantime, so it still enters the rectification loop and Red-Tags the asset,
        // the same as a reviewed decision that stays Critical.
        if original_severity == "Critical" {
            conn.execute(
                "INSERT INTO mri_fault_rectifications (fault_approval_id, parts_status, tag_status, created_date, updated_date)
                 VALUES (?1, 'Awaiting', 'Red', ?2, ?2)
                 ON CONFLICT(fault_approval_id) DO NOTHING",
                rusqlite::params![id, now],
            )
            .map_err(|e| e.to_string())?;

            let asset_id: Option<i64> = conn
                .query_row("SELECT asset_id FROM mri_reports WHERE id = ?1", [report_id], |row| row.get(0))
                .ok()
                .flatten();
            if let Some(asset_id) = asset_id {
                set_asset_tag(
                    &conn,
                    asset_id,
                    "Red",
                    &format!("Critical fault carried forward (report #{})", report_id),
                    Some(report_id),
                    &recorded_by,
                )?;
            }
        }

        log_fault_decision(
            &conn, id, report_id, "Carryforward", &original_severity, None,
            reviewer, review_method, notes.as_deref(), &recorded_by, is_provisional, None,
        )?;
        return Ok("Fault carried forward to next cycle".to_string());
    }

    // Terminal decisions: Approved, Reclassified (down or same), Rejected.
    let mut pending_repair_email: Option<i64> = None;
    // Rejected means the fault wasn't real, so it always resolves Green regardless of
    // the originally reported severity.
    let final_severity: String = if decision == "Rejected" {
        "Minor".to_string()
    } else {
        new_severity.clone().unwrap_or(original_severity.clone())
    };
    let stays_critical = final_severity == "Critical";

    conn.execute(
        "UPDATE mri_fault_approvals SET
            decision = ?1,
            new_severity = ?2,
            reviewer = ?3,
            review_method = ?4,
            notes = ?5,
            recorded_by = ?6,
            provisional_status = ?7,
            updated_date = ?8
         WHERE id = ?9",
        rusqlite::params![
            decision,
            new_severity,
            reviewer,
            review_method,
            notes,
            recorded_by,
            provisional_status,
            now,
            id
        ],
    )
    .map_err(|e| e.to_string())?;

    // Close the checklist item — every reviewed outcome closes it, Green or Red.
    conn.execute(
        "UPDATE mri_report_checklist_results SET closure_status = 'Closed' WHERE report_id = ?1 AND template_checklist_item_id = ?2",
        rusqlite::params![report_id, template_checklist_item_id],
    )
    .map_err(|e| e.to_string())?;

    // Reflect the tag on the report's "Green Tagged" footer checkbox, when the template
    // includes that field (best-effort — a template without it just skips silently).
    let green_tagged_field: Option<i64> = conn
        .query_row(
            "SELECT tff.id FROM template_footer_fields tff
             JOIN footer_field_catalog ffc ON tff.footer_field_id = ffc.id
             JOIN mri_reports r ON r.template_id = tff.template_id
             WHERE r.id = ?1 AND ffc.label = 'Green Tagged'",
            [report_id],
            |row| row.get(0),
        )
        .ok();
    if let Some(field_id) = green_tagged_field {
        let value = if stays_critical { "false" } else { "true" };
        conn.execute(
            "INSERT INTO mri_report_footer_values (report_id, template_footer_field_id, value)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(report_id, template_footer_field_id) DO UPDATE SET value = excluded.value",
            rusqlite::params![report_id, field_id, value],
        )
        .map_err(|e| e.to_string())?;
    }

    // A fault that stays Critical routes into the rectification loop — Red-Tagged until
    // repaired and verified (Diagram A).
    if stays_critical {
        conn.execute(
            "INSERT INTO mri_fault_rectifications (fault_approval_id, parts_status, tag_status, created_date, updated_date)
             VALUES (?1, 'Awaiting', 'Red', ?2, ?2)
             ON CONFLICT(fault_approval_id) DO NOTHING",
            rusqlite::params![id, now],
        )
        .map_err(|e| e.to_string())?;
    }

    // Table 3 / Figure 1: a fault that ends Moderate is closed and the unit is Green, but the
    // Operations Coordinator / Maintenance Supervisor still plans the rectification and
    // monitors the condition until it is repaired. That follow-up is a rectification row
    // with tag_status 'Planned'. It never touches the unit tag (only 'Red' rows do) and never
    // blocks report closure.
    if final_severity == "Moderate" {
        conn.execute(
            "INSERT INTO mri_fault_rectifications (fault_approval_id, parts_status, tag_status, created_date, updated_date)
             VALUES (?1, 'Awaiting', 'Planned', ?2, ?2)
             ON CONFLICT(fault_approval_id) DO NOTHING",
            rusqlite::params![id, now],
        )
        .map_err(|e| e.to_string())?;
    }

    // FB-013 (RFSM approved): the reviewer can name who will rectify a Moderate or
    // Major / Critical fault. Only applies when a rectification exists (never for Minor).
    if let Some(uid) = rectifier_user_id {
        let name: Option<String> = conn
            .query_row("SELECT name FROM app_users WHERE id = ?1", [uid], |r| r.get(0))
            .ok();
        if let Some(name) = name {
            let n = conn
                .execute(
                    "UPDATE mri_fault_rectifications SET assigned_technician = ?1, assigned_technician_user_id = ?2,
                        assigned_at = ?3, assignee_seen_at = NULL, updated_date = ?3
                     WHERE fault_approval_id = ?4 AND tag_status IN ('Red', 'Planned')",
                    rusqlite::params![name, uid, now, id],
                )
                .map_err(|e| e.to_string())?;
            if n > 0 {
                // A Red repair with someone assigned is underway (Red -> Yellow), as in the queue.
                refresh_asset_tag_for_report(&conn, report_id, reviewer)?;
                // Step 33 (8.5): remember to tell the person the repair was assigned to.
                pending_repair_email = conn
                    .query_row("SELECT id FROM mri_fault_rectifications WHERE fault_approval_id = ?1", [id], |r| r.get(0))
                    .ok();
            }
        }
    }

    // Stage 4: the Moderate decision can name who must be informed of it.
    if original_severity == "Moderate" {
        conn.execute(
            "UPDATE mri_fault_approvals SET acknowledgment_assigned_to_user_id = ?1 WHERE id = ?2",
            rusqlite::params![acknowledgment_assigned_to_user_id, id],
        )
        .map_err(|e| e.to_string())?;
    }
    log_fault_decision(
        &conn, id, report_id, decision, &original_severity, Some(final_severity.as_str()),
        reviewer, review_method, notes.as_deref(), &recorded_by, is_provisional, acknowledgment_assigned_to_user_id,
    )?;

    // Reflect the tag directly on the asset record too. The subquery naturally no-ops if
    // this report isn't linked to an asset, so no special-casing is needed.
    refresh_asset_tag_for_report(&conn, report_id, &recorded_by)?;

    // Step 33 (8.3 and 8.5): emails, as the last step. Never fail the decision.
    mail::notify_fault_decision(&conn, id, recorded_by);
    if let Some(rect_id) = pending_repair_email {
        mail::notify_repair_assigned(&conn, rect_id, reviewer);
    }

    Ok("Fault approval decision saved".to_string())
}

// Sets the unit's tag from the whole picture, not from one fault: Red while ANY Critical
// fault on the same asset is still open (Red rectification, or a submitted Critical Fail
// with no terminal decision yet, incl. Carryforward); Green only when none remain.
fn refresh_asset_tag_for_report(conn: &rusqlite::Connection, report_id: i64, changed_by: &str) -> Result<(), String> {
    let asset_id: Option<i64> = conn
        .query_row(
            "SELECT asset_id FROM mri_reports WHERE id = ?1",
            [report_id],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    let asset_id = match asset_id {
        Some(a) => a,
        None => return Ok(()),
    };

    let red_rectifications: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_fault_rectifications fr
             JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
             JOIN mri_reports r ON fa.report_id = r.id
             WHERE r.asset_id = ?1 AND fr.tag_status = 'Red'",
            [asset_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    let undecided_criticals: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_report_checklist_results res
             JOIN mri_reports r ON res.report_id = r.id
             WHERE r.asset_id = ?1
               AND r.status NOT IN ('Draft', 'Rejected')
               AND res.status = 'Fail' AND res.severity = 'Critical' AND res.repaired_on_site = 0
               AND NOT EXISTS (
                   SELECT 1 FROM mri_fault_approvals fa
                   WHERE fa.report_id = res.report_id
                     AND fa.template_checklist_item_id = res.template_checklist_item_id
                     AND fa.decision IN ('Approved', 'Reclassified', 'Rejected'))",
            [asset_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    // A Moderate fault a reviewer has raised to Critical is Pending under Critical review;
    // its result row still says Moderate, so count it from the approval row instead.
    let pending_criticals: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_fault_approvals fa
             JOIN mri_reports r ON fa.report_id = r.id
             WHERE r.asset_id = ?1
               AND r.status NOT IN ('Draft', 'Rejected')
               AND fa.original_severity = 'Critical' AND fa.decision = 'Pending'",
            [asset_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    // Manual 8.1 Yellow: the unit is being repaired / serviced. It is Yellow only while every
    // open Red rectification already has a technician assigned (repair underway) and no
    // Critical fault is still waiting for a decision; otherwise it stays Red. Still not
    // ready for service -- Green only comes from verification.
    let underway: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mri_fault_rectifications fr
             JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
             JOIN mri_reports r ON fa.report_id = r.id
             WHERE r.asset_id = ?1 AND fr.tag_status = 'Red'
               AND TRIM(COALESCE(fr.assigned_technician, '')) <> ''",
            [asset_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    let technician: Option<String> = conn
        .query_row(
            "SELECT fr.assigned_technician FROM mri_fault_rectifications fr
             JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
             JOIN mri_reports r ON fa.report_id = r.id
             WHERE r.asset_id = ?1 AND fr.tag_status = 'Red'
               AND TRIM(COALESCE(fr.assigned_technician, '')) <> ''
             ORDER BY fr.updated_date DESC LIMIT 1",
            [asset_id],
            |row| row.get(0),
        )
        .ok()
        .flatten();

    let (tag, reason) = if undecided_criticals + pending_criticals == 0
        && red_rectifications > 0
        && underway == red_rectifications
    {
        (
            "Yellow",
            format!(
                "Repair in progress (technician: {}) -- unit not ready until verified (report #{})",
                technician.unwrap_or_default().trim(),
                report_id
            ),
        )
    } else if red_rectifications + undecided_criticals + pending_criticals > 0 {
        ("Red", format!("Critical fault still open on this unit (report #{})", report_id))
    } else {
        ("Green", format!("No open Critical faults remain (report #{})", report_id))
    };
    set_asset_tag(conn, asset_id, tag, &reason, Some(report_id), changed_by)
}

// The single place that changes an asset's tag. Writes the new tag and its reason on the
// asset and, only when the tag actually changes, adds a row to asset_tag_history.
fn set_asset_tag(
    conn: &rusqlite::Connection,
    asset_id: i64,
    tag: &str,
    reason: &str,
    report_id: Option<i64>,
    changed_by: &str,
) -> Result<(), String> {
    let previous: Option<String> = conn
        .query_row("SELECT tag_status FROM assets WHERE id = ?1", [asset_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE assets SET tag_status = ?1, tag_reason = ?2 WHERE id = ?3",
        rusqlite::params![tag, reason, asset_id],
    )
    .map_err(|e| e.to_string())?;
    // A unit that returns to Green no longer needs its Red-tag exemption.
    if tag == "Green" {
        conn.execute(
            "UPDATE asset_moc_exemptions SET status = 'Closed' WHERE asset_id = ?1 AND status = 'Active'",
            [asset_id],
        )
        .map_err(|e| e.to_string())?;
    }
    if previous.as_deref() != Some(tag) {
        conn.execute(
            "INSERT INTO asset_tag_history (asset_id, tag_status, previous_tag_status, reason, report_id, changed_by, changed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![asset_id, tag, previous, reason, report_id, changed_by, chrono_now()],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct MocExemptionInput {
    asset_id: i64,
    moc_reference: String,
    approved_by: String,
    limitations: String,
    required_controls: String,
    valid_from: String,
    valid_until: String,
    return_conditions: String,
}

#[derive(Serialize, Deserialize)]
struct MocExemption {
    id: i64,
    asset_id: i64,
    moc_reference: String,
    approved_by: String,
    limitations: String,
    required_controls: String,
    valid_from: String,
    valid_until: String,
    return_conditions: String,
    status: String,
    created_by: Option<String>,
    created_at: String,
    revoked_by: Option<String>,
    revoked_at: Option<String>,
    revoke_reason: Option<String>,
    // True only while status is Active and today falls inside the validity period.
    is_valid: bool,
}

#[tauri::command]
fn create_moc_exemption(exemption: MocExemptionInput, created_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    let required = [
        ("MOC reference", &exemption.moc_reference),
        ("Approved by", &exemption.approved_by),
        ("Equipment limitations", &exemption.limitations),
        ("Required controls", &exemption.required_controls),
        ("Conditions for return to service", &exemption.return_conditions),
        ("Valid from", &exemption.valid_from),
        ("Valid until", &exemption.valid_until),
    ];
    for (label, value) in required.iter() {
        if value.trim().is_empty() {
            return Err(format!("{} is required", label));
        }
    }
    if exemption.valid_until.trim() < exemption.valid_from.trim() {
        return Err("Valid until cannot be earlier than valid from".to_string());
    }
    let tag: Option<String> = conn
        .query_row("SELECT tag_status FROM assets WHERE id = ?1", [exemption.asset_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if !matches!(tag.as_deref(), Some("Red") | Some("Yellow")) {
        return Err("An exemption can only be recorded for a Red- or Yellow-tagged unit".to_string());
    }
    conn.execute(
        "INSERT INTO asset_moc_exemptions (asset_id, moc_reference, approved_by, limitations, required_controls, valid_from, valid_until, return_conditions, status, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'Active', ?9, ?10)",
        rusqlite::params![
            exemption.asset_id,
            exemption.moc_reference.trim(),
            exemption.approved_by.trim(),
            exemption.limitations.trim(),
            exemption.required_controls.trim(),
            exemption.valid_from.trim(),
            exemption.valid_until.trim(),
            exemption.return_conditions.trim(),
            created_by,
            chrono_now()
        ],
    )
    .map_err(|e| e.to_string())?;
    // Step 33 (8.9): email the Maintenance Manager / FSM for the unit's country.
    mail::notify_moc(&conn, conn.last_insert_rowid(), &created_by);
    Ok("Exemption recorded".to_string())
}

#[tauri::command]
fn revoke_moc_exemption(id: i64, revoked_by: String, reason: String) -> Result<String, String> {
    let conn = get_connection()?;
    if reason.trim().is_empty() {
        return Err("A reason is required to revoke an exemption".to_string());
    }
    let rows = conn
        .execute(
            "UPDATE asset_moc_exemptions SET status = 'Revoked', revoked_by = ?1, revoked_at = ?2, revoke_reason = ?3
             WHERE id = ?4 AND status = 'Active'",
            rusqlite::params![revoked_by, chrono_now(), reason.trim(), id],
        )
        .map_err(|e| e.to_string())?;
    if rows == 0 {
        return Err("Exemption not found or no longer active".to_string());
    }
    // Step 33 (8.9): email the Maintenance Manager / FSM for the unit's country.
    mail::notify_moc(&conn, id, &revoked_by);
    Ok("Exemption revoked".to_string())
}

#[tauri::command]
fn get_moc_exemptions(asset_id: i64) -> Result<Vec<MocExemption>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, asset_id, moc_reference, approved_by, limitations, required_controls, valid_from, valid_until,
                    return_conditions, status, created_by, created_at, revoked_by, revoked_at, revoke_reason,
                    CASE WHEN status = 'Active' AND date('now', 'localtime') BETWEEN valid_from AND valid_until THEN 1 ELSE 0 END
             FROM asset_moc_exemptions WHERE asset_id = ?1 ORDER BY id DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([asset_id], |row| {
            Ok(MocExemption {
                id: row.get(0)?,
                asset_id: row.get(1)?,
                moc_reference: row.get(2)?,
                approved_by: row.get(3)?,
                limitations: row.get(4)?,
                required_controls: row.get(5)?,
                valid_from: row.get(6)?,
                valid_until: row.get(7)?,
                return_conditions: row.get(8)?,
                status: row.get(9)?,
                created_by: row.get(10)?,
                created_at: row.get(11)?,
                revoked_by: row.get(12)?,
                revoked_at: row.get(13)?,
                revoke_reason: row.get(14)?,
                is_valid: row.get::<_, i32>(15)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct AssetTagHistoryEntry {
    id: i64,
    asset_id: i64,
    tag_status: String,
    previous_tag_status: Option<String>,
    reason: Option<String>,
    report_id: Option<i64>,
    changed_by: Option<String>,
    changed_at: String,
}

#[tauri::command]
fn get_asset_tag_history(asset_id: i64) -> Result<Vec<AssetTagHistoryEntry>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, asset_id, tag_status, previous_tag_status, reason, report_id, changed_by, changed_at
             FROM asset_tag_history WHERE asset_id = ?1 ORDER BY id DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([asset_id], |row| {
            Ok(AssetTagHistoryEntry {
                id: row.get(0)?,
                asset_id: row.get(1)?,
                tag_status: row.get(2)?,
                previous_tag_status: row.get(3)?,
                reason: row.get(4)?,
                report_id: row.get(5)?,
                changed_by: row.get(6)?,
                changed_at: row.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn confirm_provisional_approval(id: i64, confirmed_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    let confirmed_by = confirmed_by.trim();
    if confirmed_by.is_empty() {
        return Err("Confirmed-by name is required".to_string());
    }

    let provisional_status: Option<String> = conn
        .query_row(
            "SELECT provisional_status FROM mri_fault_approvals WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if provisional_status.as_deref() != Some("Provisional") {
        return Err("This entry is not awaiting confirmation".to_string());
    }

    let now = chrono_now();
    conn.execute(
        "UPDATE mri_fault_approvals SET provisional_status = 'Confirmed', confirmed_by = ?1, confirmed_date = ?2, updated_date = ?2 WHERE id = ?3",
        rusqlite::params![confirmed_by, now, id],
    )
    .map_err(|e| e.to_string())?;
    Ok("Provisional entry confirmed".to_string())
}

#[derive(Serialize, Deserialize)]
struct MriFaultRectification {
    id: i64,
    fault_approval_id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    asset_code: Option<String>,
    checklist_description: Option<String>,
    assigned_technician: Option<String>,
    parts_status: String,
    repair_date: Option<String>,
    verified_by: Option<String>,
    verified_date: Option<String>,
    tag_status: String,
    created_date: String,
    updated_date: String,
    limitations_note: Option<String>,
    limitations_informed_by: Option<String>,
    limitations_informed_date: Option<String>,
    awaited_part: Option<String>,
    action_taken: Option<String>,
    assigned_technician_user_id: Option<i64>,
}

const MRI_FAULT_RECTIFICATION_SELECT: &str =
    "SELECT fr.id, fr.fault_approval_id, fa.report_id, fa.template_checklist_item_id,
                a.asset_code, cd.description,
                fr.assigned_technician, fr.parts_status, fr.repair_date,
                fr.verified_by, fr.verified_date, fr.tag_status, fr.created_date, fr.updated_date,
                fr.limitations_note, fr.limitations_informed_by, fr.limitations_informed_date, fr.awaited_part, fr.action_taken,
                fr.assigned_technician_user_id
         FROM mri_fault_rectifications fr
         JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
         JOIN mri_reports rep ON fa.report_id = rep.id
         LEFT JOIN assets a ON rep.asset_id = a.id
         LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id";

fn map_mri_fault_rectification_row(row: &rusqlite::Row) -> rusqlite::Result<MriFaultRectification> {
    Ok(MriFaultRectification {
        id: row.get(0)?,
        fault_approval_id: row.get(1)?,
        report_id: row.get(2)?,
        template_checklist_item_id: row.get(3)?,
        asset_code: row.get(4)?,
        checklist_description: row.get(5)?,
        assigned_technician: row.get(6)?,
        parts_status: row.get(7)?,
        repair_date: row.get(8)?,
        verified_by: row.get(9)?,
        verified_date: row.get(10)?,
        tag_status: row.get(11)?,
        created_date: row.get(12)?,
        updated_date: row.get(13)?,
        limitations_note: row.get(14)?,
        limitations_informed_by: row.get(15)?,
        limitations_informed_date: row.get(16)?,
        awaited_part: row.get(17)?,
        action_taken: row.get(18)?,
        assigned_technician_user_id: row.get(19)?,
    })
}

#[tauri::command]
fn get_mri_fault_rectifications(report_id: i64) -> Result<Vec<MriFaultRectification>, String> {
    let conn = get_connection()?;
    let sql = format!(
        "{} WHERE fa.report_id = ?1 ORDER BY fr.created_date DESC",
        MRI_FAULT_RECTIFICATION_SELECT
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([report_id], map_mri_fault_rectification_row)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

// Cross-report queue of faults awaiting rectification (Red-Tagged Critical faults, plus
// Moderate faults still being planned and monitored), for the
// Rectification Queue screen (Diagram A's repair loop). Country-scoped: uses its own query
// (rather than MRI_FAULT_RECTIFICATION_SELECT) so it can pull in the asset's country without
// changing the shared per-report query or struct.
#[tauri::command]
fn get_pending_mri_fault_rectifications(viewer_user_id: i64) -> Result<Vec<MriFaultRectification>, String> {
    let conn = get_connection()?;
    let restriction = user_country_restriction(&conn, viewer_user_id)?;
    let sql = "SELECT fr.id, fr.fault_approval_id, fa.report_id, fa.template_checklist_item_id,
                a.asset_code, cd.description,
                fr.assigned_technician, fr.parts_status, fr.repair_date,
                fr.verified_by, fr.verified_date, fr.tag_status, fr.created_date, fr.updated_date,
                fr.limitations_note, fr.limitations_informed_by, fr.limitations_informed_date, fr.awaited_part, fr.action_taken, fr.assigned_technician_user_id, a.country
         FROM mri_fault_rectifications fr
         JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
         JOIN mri_reports rep ON fa.report_id = rep.id
         LEFT JOIN assets a ON rep.asset_id = a.id
         LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         WHERE fr.tag_status IN ('Red', 'Planned') ORDER BY fr.created_date DESC";
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let country: Option<String> = row.get(20)?;
            Ok((map_mri_fault_rectification_row(row)?, country))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, country): &(MriFaultRectification, Option<String>)| match &restriction {
            None => true,
            Some(allowed) => country.as_deref().map_or(false, |c| allowed.iter().any(|a| a == c)),
        })
        .map(|(row, _)| row)
        .collect();
    Ok(rows)
}

// ---- FB-013 (RFSM approved): the reviewer assigns the person who will rectify a fault ----
// Moderate and Major / Critical only (Minor faults have no rectification). The assignee is a
// user, so they can be told; the queue still shows the name for printouts and history.
#[derive(Serialize)]
struct MyRepairAssignment {
    rectification_id: i64,
    report_id: i64,
    asset_code: Option<String>,
    item: Option<String>,
    tag_status: String,
    assigned_at: Option<String>,
    seen: bool,
}

#[tauri::command]
fn get_my_repair_assignments(user_id: i64) -> Result<Vec<MyRepairAssignment>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT fr.id, fa.report_id, a.asset_code, cd.description, fr.tag_status, fr.assigned_at, fr.assignee_seen_at IS NOT NULL
             FROM mri_fault_rectifications fr
             JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
             JOIN mri_reports rep ON fa.report_id = rep.id
             LEFT JOIN assets a ON rep.asset_id = a.id
             LEFT JOIN template_checklist_items tci ON fa.template_checklist_item_id = tci.id
             LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
             WHERE fr.assigned_technician_user_id = ?1 AND fr.tag_status IN ('Red', 'Planned')
             ORDER BY fr.assigned_at DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([user_id], |row| {
            Ok(MyRepairAssignment {
                rectification_id: row.get(0)?,
                report_id: row.get(1)?,
                asset_code: row.get(2)?,
                item: row.get(3)?,
                tag_status: row.get(4)?,
                assigned_at: row.get(5)?,
                seen: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn mark_repair_assignments_seen(user_id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    conn.execute(
        "UPDATE mri_fault_rectifications SET assignee_seen_at = ?2
         WHERE assigned_technician_user_id = ?1 AND assignee_seen_at IS NULL",
        rusqlite::params![user_id, chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    Ok("Seen".to_string())
}

fn valid_parts_status(s: &str) -> bool {
    matches!(s, "Awaiting" | "Ordered" | "Available")
}

#[derive(Serialize, Deserialize)]
struct MriFaultRectificationUpdate {
    id: i64,
    assigned_technician: Option<String>,
    parts_status: String,
    repair_date: Option<String>,
    #[serde(default)]
    updated_by: Option<String>,
    #[serde(default)]
    awaited_part: Option<String>,
    // FB-013: the user picked as the person who will rectify the fault (None = typed name).
    #[serde(default)]
    assigned_technician_user_id: Option<i64>,
}

// Updates the in-progress repair plan (technician, parts, repair date). Does not touch
// verification/tag_status -- that is the separate, terminal verify_mri_fault_rectification
// action, so "who signed off on removing the Red Tag" always has its own explicit step.
#[tauri::command]
fn update_mri_fault_rectification(update: MriFaultRectificationUpdate) -> Result<String, String> {
    let conn = get_connection()?;
    if !valid_parts_status(&update.parts_status) {
        return Err("Invalid parts status".to_string());
    }
    let now = chrono_now();
    // FB-013: when a user is picked, store their id (and their name as it is in MMS); a new
    // assignee is told until they open the Rectification Queue.
    let picked: Option<(i64, String)> = update.assigned_technician_user_id.and_then(|uid| {
        conn.query_row("SELECT id, name FROM app_users WHERE id = ?1", [uid], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()
    });
    let tech_name: Option<String> = match &picked {
        Some((_, n)) => Some(n.clone()),
        None => update.assigned_technician.clone(),
    };
    let tech_id: Option<i64> = picked.as_ref().map(|(i, _)| *i);
    conn.execute(
        "UPDATE mri_fault_rectifications SET
            assigned_at = CASE WHEN ?1 IS NOT NULL AND COALESCE(assigned_technician_user_id, -1) <> ?1 THEN ?2 ELSE assigned_at END,
            assignee_seen_at = CASE WHEN ?1 IS NOT NULL AND COALESCE(assigned_technician_user_id, -1) <> ?1 THEN NULL ELSE assignee_seen_at END,
            assigned_technician_user_id = ?1
         WHERE id = ?3 AND tag_status IN ('Red', 'Planned')",
        rusqlite::params![tech_id, now, update.id],
    )
    .map_err(|e| e.to_string())?;
    let rows_affected = conn.execute(
        "UPDATE mri_fault_rectifications SET assigned_technician = ?1, parts_status = ?2, repair_date = ?3, updated_date = ?4, awaited_part = ?6 WHERE id = ?5 AND tag_status IN ('Red', 'Planned')",
        rusqlite::params![
            tech_name,
            update.parts_status,
            update.repair_date,
            now,
            update.id,
            // Kept only while parts are not yet available.
            update
                .awaited_part
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && update.parts_status != "Available")
        ],
    ).map_err(|e| e.to_string())?;
    if rows_affected == 0 {
        return Err("Rectification not found or already verified".to_string());
    }
    // Assigning (or removing) the technician moves the unit Red <-> Yellow (repair underway).
    let report_id: Option<i64> = conn
        .query_row(
            "SELECT fa.report_id FROM mri_fault_rectifications fr
             JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id WHERE fr.id = ?1",
            [update.id],
            |row| row.get(0),
        )
        .ok();
    if let Some(rid) = report_id {
        let who = update
            .updated_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("System")
            .to_string();
        refresh_asset_tag_for_report(&conn, rid, &who)?;
    }
    // Step 33 (8.5): email the assignee only when the person changed in this update
    // (assigned_at is set to now only then). Never fails the update.
    let newly_assigned: bool = tech_id.is_some()
        && conn
            .query_row("SELECT COALESCE(assigned_at, '') FROM mri_fault_rectifications WHERE id = ?1", [update.id], |r| r.get::<_, String>(0))
            .map(|a| a == now)
            .unwrap_or(false);
    if newly_assigned {
        let who = update.updated_by.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("System");
        mail::notify_repair_assigned(&conn, update.id, who);
    }
    Ok("Rectification updated".to_string())
}

// Figure 4: while a fault is open the field team is informed of the equipment's
// limitations (what the unit must not be used for). Recorded on the rectification with who
// informed them and when.
#[tauri::command]
fn record_equipment_limitations(id: i64, note: String, informed_by: String) -> Result<String, String> {
    let conn = get_connection()?;
    if note.trim().is_empty() {
        return Err("Describe the equipment limitations communicated to the field team.".to_string());
    }
    if informed_by.trim().is_empty() {
        return Err("Informed-by name is required".to_string());
    }
    let n = conn
        .execute(
            "UPDATE mri_fault_rectifications SET limitations_note = ?1, limitations_informed_by = ?2, limitations_informed_date = ?3
             WHERE id = ?4 AND tag_status IN ('Red', 'Planned')",
            rusqlite::params![note.trim(), informed_by.trim(), chrono_now(), id],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("Rectification not found or already verified".to_string());
    }
    Ok("Limitations recorded".to_string())
}

// Terminal step of the repair loop: records who verified the repair, flips tag_status
// Red -> Green, and reflects that on the report's "Green Tagged" footer checkbox
// (mirrors the same best-effort footer logic in set_mri_fault_approval_decision).
#[tauri::command]
fn verify_mri_fault_rectification(
    id: i64,
    verified_by: String,
    function_test_passed: bool,
    action_taken: Option<String>,
) -> Result<String, String> {
    let conn = get_connection()?;
    let verified_by = verified_by.trim();
    if verified_by.is_empty() {
        return Err("Verified-by name is required".to_string());
    }
    // FB-022 (RFSM approved): Action Taken is mandatory when the fault is closed.
    let action_taken = action_taken.as_deref().map(str::trim).unwrap_or("").to_string();
    if action_taken.is_empty() {
        return Err("Write what was done to fix the fault (Action Taken) before closing it.".to_string());
    }
    // Figure 4: a repair is only verified after the technician did the work, the repair
    // date is on record and the unit passed a function test.
    if !function_test_passed {
        return Err("Confirm that the function test was performed and passed before verifying the repair.".to_string());
    }
    let (tech, repair_date, current_tag): (Option<String>, Option<String>, String) = conn
        .query_row(
            "SELECT assigned_technician, repair_date, tag_status FROM mri_fault_rectifications WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| "Rectification not found or already verified".to_string())?;
    if current_tag == "Red" {
        if tech.as_deref().map_or(true, |t| t.trim().is_empty()) {
            return Err("Assign the technician who did the repair before verifying it.".to_string());
        }
        if repair_date.as_deref().map_or(true, |d| d.trim().is_empty()) {
            return Err("Record the repair date before verifying the repair.".to_string());
        }
    }

    let found: Option<(i64, String)> = conn
        .query_row(
            "SELECT fa.report_id, fr.tag_status FROM mri_fault_rectifications fr
             JOIN mri_fault_approvals fa ON fr.fault_approval_id = fa.id
             WHERE fr.id = ?1 AND fr.tag_status IN ('Red', 'Planned')",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let (report_id, was_status) = match found {
        Some(f) => f,
        None => return Err("Rectification not found or already verified".to_string()),
    };
    // A Moderate follow-up ('Planned') was already Green-Tagged when it was reviewed, so
    // verifying it must not touch the report's Green Tagged footer; only a Red repair does.
    let was_red = was_status == "Red";

    let now = chrono_now();
    conn.execute(
        "UPDATE mri_fault_rectifications SET verified_by = ?1, verified_date = ?2, tag_status = 'Green', function_test_passed = 1, updated_date = ?2, action_taken = ?4 WHERE id = ?3",
        rusqlite::params![verified_by, now, id, action_taken],
    )
    .map_err(|e| e.to_string())?;

    let green_tagged_field: Option<i64> = conn
        .query_row(
            "SELECT tff.id FROM template_footer_fields tff
             JOIN footer_field_catalog ffc ON tff.footer_field_id = ffc.id
             JOIN mri_reports r ON r.template_id = tff.template_id
             WHERE r.id = ?1 AND ffc.label = 'Green Tagged'",
            [report_id],
            |row| row.get(0),
        )
        .ok();
    if let (Some(field_id), true) = (green_tagged_field, was_red) {
        conn.execute(
            "INSERT INTO mri_report_footer_values (report_id, template_footer_field_id, value)
             VALUES (?1, ?2, 'true')
             ON CONFLICT(report_id, template_footer_field_id) DO UPDATE SET value = excluded.value",
            rusqlite::params![report_id, field_id],
        )
        .map_err(|e| e.to_string())?;
    }

    // Flip the asset's own tag back to Green now that the repair is verified.
    // Green only if no other Critical fault on this unit is still open.
    refresh_asset_tag_for_report(&conn, report_id, verified_by)?;

    // Step 33 (8.6): email the operator and Job Supervisor(s). Never fails the verification.
    mail::notify_repair_verified(&conn, id, verified_by);

    Ok("Rectification verified -- tag removed".to_string())
}

#[derive(Serialize, Deserialize)]
struct MriReportMidValue {
    id: i64,
    report_id: i64,
    template_mid_field_id: i64,
    value: Option<String>,
    route_points: Option<String>,
}

#[tauri::command]
fn get_mri_report_mid_values(report_id: i64) -> Result<Vec<MriReportMidValue>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, report_id, template_mid_field_id, value, route_points FROM mri_report_mid_values WHERE report_id = ?1"
    ).map_err(|e| e.to_string())?;
    let values = stmt
        .query_map([report_id], |row| {
            Ok(MriReportMidValue {
                id: row.get(0)?,
                report_id: row.get(1)?,
                template_mid_field_id: row.get(2)?,
                value: row.get(3)?,
                route_points: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(values)
}

#[tauri::command]
fn set_mri_report_mid_value(
    report_id: i64,
    template_mid_field_id: i64,
    value: String,
    route_points: Option<String>,
    updated_by: Option<String>,
) -> Result<String, String> {
    let conn = get_connection()?;
    let old_mid: Option<String> = conn
        .query_row(
            "SELECT value FROM mri_report_mid_values WHERE report_id = ?1 AND template_mid_field_id = ?2",
            rusqlite::params![report_id, template_mid_field_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten();
    conn.execute(
        "INSERT INTO mri_report_mid_values (report_id, template_mid_field_id, value, route_points, updated_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(report_id, template_mid_field_id) DO UPDATE SET
            value = excluded.value, route_points = excluded.route_points,
            updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        rusqlite::params![report_id, template_mid_field_id, value, route_points, updated_by, chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    if report_status(&conn, report_id).map_or(false, |s| s != "Draft") {
        let label = report_edit_label(&conn, "Distance", template_mid_field_id);
        log_report_edit(&conn, report_id, "Distance", &label, "Value", old_mid.as_deref(), Some(value.as_str()), updated_by.as_deref());
    }
    Ok("Mid value saved".to_string())
}

#[derive(Serialize, Deserialize)]
struct MriReportFooterValue {
    id: i64,
    report_id: i64,
    template_footer_field_id: i64,
    value: Option<String>,
}

#[tauri::command]
fn get_mri_report_footer_values(report_id: i64) -> Result<Vec<MriReportFooterValue>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, report_id, template_footer_field_id, value FROM mri_report_footer_values WHERE report_id = ?1"
    ).map_err(|e| e.to_string())?;
    let values = stmt
        .query_map([report_id], |row| {
            Ok(MriReportFooterValue {
                id: row.get(0)?,
                report_id: row.get(1)?,
                template_footer_field_id: row.get(2)?,
                value: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(values)
}

#[tauri::command]
fn set_mri_report_footer_value(
    report_id: i64,
    template_footer_field_id: i64,
    value: String,
    updated_by: Option<String>,
) -> Result<String, String> {
    let conn = get_connection()?;
    let old_footer: Option<String> = conn
        .query_row(
            "SELECT value FROM mri_report_footer_values WHERE report_id = ?1 AND template_footer_field_id = ?2",
            rusqlite::params![report_id, template_footer_field_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten();
    conn.execute(
        "INSERT INTO mri_report_footer_values (report_id, template_footer_field_id, value, updated_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(report_id, template_footer_field_id) DO UPDATE SET
            value = excluded.value, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        rusqlite::params![report_id, template_footer_field_id, value, updated_by, chrono_now()],
    )
    .map_err(|e| e.to_string())?;
    // FB-006: sign-offs such as Cleaned / Function tested / Pressure tested recorded by the
    // Job Supervisor after submission are logged with a timestamp.
    if report_status(&conn, report_id).map_or(false, |s| s != "Draft") {
        let label = report_edit_label(&conn, "Sign-off", template_footer_field_id);
        log_report_edit(&conn, report_id, "Sign-off", &label, "Value", old_footer.as_deref(), Some(value.as_str()), updated_by.as_deref());
    }
    Ok("Footer value saved".to_string())
}

// --- Supporting photos/files attached to a checklist item's result on a report ---

#[derive(Serialize, Deserialize)]
struct MriReportAttachment {
    id: i64,
    report_id: i64,
    template_checklist_item_id: i64,
    file_name: String,
    file_type: String,
    data: String,
    uploaded_date: String,
    uploaded_by: Option<String>,
}

#[tauri::command]
fn get_mri_report_attachments(report_id: i64) -> Result<Vec<MriReportAttachment>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT id, report_id, template_checklist_item_id, file_name, file_type, data, uploaded_date, uploaded_by
             FROM mri_report_attachments WHERE report_id = ?1 ORDER BY uploaded_date",
        )
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([report_id], |row| {
            Ok(MriReportAttachment {
                id: row.get(0)?,
                report_id: row.get(1)?,
                template_checklist_item_id: row.get(2)?,
                file_name: row.get(3)?,
                file_type: row.get(4)?,
                data: row.get(5)?,
                uploaded_date: row.get(6)?,
                uploaded_by: row.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn add_mri_report_attachment(
    report_id: i64,
    template_checklist_item_id: i64,
    file_name: String,
    file_type: String,
    data: String,
    uploaded_by: Option<String>,
) -> Result<i64, String> {
    let conn = get_connection()?;
    if data.trim().is_empty() {
        return Err("File data cannot be empty".to_string());
    }
    let now = chrono_now();
    conn.execute(
        "INSERT INTO mri_report_attachments (report_id, template_checklist_item_id, file_name, file_type, data, uploaded_date, uploaded_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![report_id, template_checklist_item_id, file_name, file_type, data, now, uploaded_by],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

#[tauri::command]
fn delete_mri_report_attachment(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    conn.execute("DELETE FROM mri_report_attachments WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Attachment deleted".to_string())
}

#[derive(Serialize, Deserialize)]
struct LookupValue {
    id: i64,
    criteria: String,
    name: String,
    active: bool,
}

#[tauri::command]
fn get_lookup_criteria() -> Result<Vec<String>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT DISTINCT criteria FROM lookups ORDER BY criteria")
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn get_lookups(criteria: String) -> Result<Vec<LookupValue>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, criteria, name, active FROM lookups WHERE criteria = ?1 ORDER BY name")
        .map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([criteria], |row| {
            Ok(LookupValue {
                id: row.get(0)?,
                criteria: row.get(1)?,
                name: row.get(2)?,
                active: row.get::<_, i32>(3)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(items)
}

#[tauri::command]
fn create_lookup(criteria: String, name: String) -> Result<String, String> {
    let conn = get_connection()?;
    let criteria = criteria.trim();
    let name = name.trim();
    if criteria.is_empty() || name.is_empty() {
        return Err("Criteria and name cannot be empty".to_string());
    }
    let existing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM lookups WHERE criteria = ?1 AND name = ?2",
            rusqlite::params![criteria, name],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if existing > 0 {
        return Err(format!("'{}' already exists under {}", name, criteria));
    }
    conn.execute(
        "INSERT INTO lookups (criteria, name, active) VALUES (?1, ?2, 1)",
        rusqlite::params![criteria, name],
    )
    .map_err(|e| e.to_string())?;
    Ok("Lookup value added".to_string())
}

#[tauri::command]
fn update_lookup(item: LookupValue) -> Result<String, String> {
    let conn = get_connection()?;
    let name = item.name.trim();
    if name.is_empty() {
        return Err("Name cannot be empty".to_string());
    }
    conn.execute(
        "UPDATE lookups SET name = ?1, active = ?2 WHERE id = ?3",
        rusqlite::params![name, item.active as i32, item.id],
    )
    .map_err(|e| e.to_string())?;
    Ok("Lookup value updated".to_string())
}

#[tauri::command]
fn delete_lookup(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    conn.execute("DELETE FROM lookups WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("Lookup value deleted".to_string())
}

#[tauri::command]
fn bulk_create_lookups(criteria: String, names: Vec<String>) -> Result<String, String> {
    let conn = get_connection()?;
    let criteria = criteria.trim();
    let mut added = 0;
    let mut skipped = 0;
    for name in names {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            skipped += 1;
            continue;
        }
        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM lookups WHERE criteria = ?1 AND name = ?2",
                rusqlite::params![criteria, &trimmed],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if existing > 0 {
            skipped += 1;
            continue;
        }
        conn.execute(
            "INSERT INTO lookups (criteria, name, active) VALUES (?1, ?2, 1)",
            rusqlite::params![criteria, trimmed],
        )
        .map_err(|e| e.to_string())?;
        added += 1;
    }
    Ok(format!(
        "{} added, {} skipped (duplicates or empty)",
        added, skipped
    ))
}

// A "criteria" isn't its own table — it's just the distinct `criteria` column value shared
// by a group of lookup rows — so renaming/deleting one means renaming/deleting every row
// that carries that value.
#[tauri::command]
fn rename_lookup_criteria(old_criteria: String, new_criteria: String) -> Result<String, String> {
    let conn = get_connection()?;
    let old_criteria = old_criteria.trim();
    let new_criteria = new_criteria.trim().to_uppercase();
    if old_criteria.is_empty() || new_criteria.is_empty() {
        return Err("Criteria name cannot be empty".to_string());
    }
    if old_criteria == new_criteria {
        return Ok("No change".to_string());
    }
    let clash: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM lookups WHERE criteria = ?1",
            [&new_criteria],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if clash > 0 {
        return Err(format!(
            "A criteria named '{}' already exists",
            new_criteria
        ));
    }
    conn.execute(
        "UPDATE lookups SET criteria = ?1 WHERE criteria = ?2",
        rusqlite::params![new_criteria, old_criteria],
    )
    .map_err(|e| e.to_string())?;
    Ok("Criteria renamed".to_string())
}

#[tauri::command]
fn delete_lookup_criteria(criteria: String) -> Result<String, String> {
    let conn = get_connection()?;
    let criteria = criteria.trim();
    if criteria.is_empty() {
        return Err("Criteria cannot be empty".to_string());
    }
    let count = conn
        .execute("DELETE FROM lookups WHERE criteria = ?1", [criteria])
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "Criteria '{}' deleted ({} value{} removed)",
        criteria,
        count,
        if count == 1 { "" } else { "s" }
    ))
}

#[tauri::command]
fn get_previous_engine_hours(
    asset_id: i64,
    current_report_id: i64,
) -> Result<Option<String>, String> {
    let conn = get_connection()?;

    let prev_report_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM mri_reports WHERE asset_id = ?1 AND id < ?2 AND status = 'Approved' ORDER BY id DESC LIMIT 1",
            rusqlite::params![asset_id, current_report_id],
            |row| row.get(0),
        )
        .ok();

    let Some(prev_id) = prev_report_id else {
        return Ok(None);
    };

    let field_catalog_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM header_field_catalog WHERE label = 'Current Engine Hours'",
            [],
            |row| row.get(0),
        )
        .ok();

    let Some(catalog_id) = field_catalog_id else {
        return Ok(None);
    };

    let value: Option<String> = conn
        .query_row(
            "SELECT v.value FROM mri_report_header_values v
         JOIN template_header_fields thf ON v.template_header_field_id = thf.id
         WHERE v.report_id = ?1 AND thf.header_field_id = ?2",
            rusqlite::params![prev_id, catalog_id],
            |row| row.get(0),
        )
        .ok();

    Ok(value)
}

#[tauri::command]
fn get_previous_compliance_stage(
    asset_id: i64,
    current_report_id: i64,
) -> Result<Option<String>, String> {
    let conn = get_connection()?;

    let prev_report_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM mri_reports WHERE asset_id = ?1 AND id < ?2 AND status = 'Approved' ORDER BY id DESC LIMIT 1",
            rusqlite::params![asset_id, current_report_id],
            |row| row.get(0),
        )
        .ok();

    let Some(prev_id) = prev_report_id else {
        return Ok(None);
    };

    Ok(get_compliance_stage(&conn, prev_id))
}

#[tauri::command]
fn export_mri_templates_backup() -> Result<String, String> {
    let conn = get_connection()?;

    let mut tmpl_stmt = conn
        .prepare(
            "SELECT t.id, t.template_name, t.status, at.description
         FROM mri_templates t JOIN asset_types at ON t.asset_type_id = at.id",
        )
        .map_err(|e| e.to_string())?;

    let templates_meta: Vec<(i64, String, String, String)> = tmpl_stmt
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut templates_json = Vec::new();

    for (tmpl_id, template_name, status, asset_type) in templates_meta {
        let mut hf_stmt = conn.prepare(
            "SELECT hfc.label, thf.label_override, thf.data_type, thf.required, thf.display_order, thf.default_value
             FROM template_header_fields thf JOIN header_field_catalog hfc ON thf.header_field_id = hfc.id
             WHERE thf.template_id = ?1"
        ).map_err(|e| e.to_string())?;
        let header_fields: Vec<serde_json::Value> = hf_stmt
            .query_map([tmpl_id], |row| {
                Ok(serde_json::json!({
                    "label": row.get::<_, String>(0)?,
                    "label_override": row.get::<_, Option<String>>(1)?,
                    "data_type": row.get::<_, String>(2)?,
                    "required": row.get::<_, i32>(3)? != 0,
                    "display_order": row.get::<_, i64>(4)?,
                    "default_value": row.get::<_, Option<String>>(5)?,
                }))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        let mut ci_stmt = conn
            .prepare(
                "SELECT cd.code, cs.name, tci.severity, tci.display_order, tci.required
             FROM template_checklist_items tci
             JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
             LEFT JOIN checklist_sections cs ON tci.section_id = cs.id
             WHERE tci.template_id = ?1 AND tci.adhoc_report_id IS NULL",
            )
            .map_err(|e| e.to_string())?;
        let checklist_items: Vec<serde_json::Value> = ci_stmt
            .query_map([tmpl_id], |row| {
                Ok(serde_json::json!({
                    "code": row.get::<_, String>(0)?,
                    "section": row.get::<_, Option<String>>(1)?,
                    "severity": row.get::<_, Option<String>>(2)?,
                    "display_order": row.get::<_, i64>(3)?,
                    "required": row.get::<_, i32>(4)? != 0,
                }))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        let mut mf_stmt = conn
            .prepare(
                "SELECT mfc.label, tmf.display_order
             FROM template_mid_fields tmf JOIN mid_field_catalog mfc ON tmf.mid_field_id = mfc.id
             WHERE tmf.template_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mid_fields: Vec<serde_json::Value> = mf_stmt
            .query_map([tmpl_id], |row| {
                Ok(serde_json::json!({
                    "label": row.get::<_, String>(0)?,
                    "display_order": row.get::<_, i64>(1)?,
                }))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        let mut ff_stmt = conn.prepare(
            "SELECT ffc.label, tff.display_order
             FROM template_footer_fields tff JOIN footer_field_catalog ffc ON tff.footer_field_id = ffc.id
             WHERE tff.template_id = ?1"
        ).map_err(|e| e.to_string())?;
        let footer_fields: Vec<serde_json::Value> = ff_stmt
            .query_map([tmpl_id], |row| {
                Ok(serde_json::json!({
                    "label": row.get::<_, String>(0)?,
                    "display_order": row.get::<_, i64>(1)?,
                }))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        templates_json.push(serde_json::json!({
            "template_name": template_name,
            "asset_type": asset_type,
            "status": status,
            "header_fields": header_fields,
            "checklist_items": checklist_items,
            "mid_fields": mid_fields,
            "footer_fields": footer_fields,
        }));
    }

    let backup = serde_json::json!({
        "backup_type": "mri_templates",
        "version": 1,
        "templates": templates_json,
    });

    serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())
}

#[tauri::command]
fn import_mri_templates_backup(backup_json: String) -> Result<String, String> {
    let conn = get_connection()?;
    let backup: serde_json::Value =
        serde_json::from_str(&backup_json).map_err(|e| e.to_string())?;
    let templates = backup["templates"]
        .as_array()
        .ok_or("Missing 'templates' array in backup file")?;

    let mut added = 0;
    let mut skipped = 0;
    let mut warnings: Vec<String> = Vec::new();

    for t in templates {
        let template_name = t["template_name"].as_str().unwrap_or("").to_string();
        let asset_type_desc = t["asset_type"].as_str().unwrap_or("");
        if template_name.is_empty() {
            skipped += 1;
            continue;
        }

        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mri_templates WHERE template_name = ?1",
                [&template_name],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if existing > 0 {
            skipped += 1;
            warnings.push(format!("'{}' already exists, skipped", template_name));
            continue;
        }

        let asset_type_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM asset_types WHERE description = ?1",
                [asset_type_desc],
                |row| row.get(0),
            )
            .ok();
        let Some(asset_type_id) = asset_type_id else {
            skipped += 1;
            warnings.push(format!(
                "'{}' skipped — asset type '{}' not found, create it first",
                template_name, asset_type_desc
            ));
            continue;
        };
        // One template per kind of unit.
        if let Some(existing) = current_template_for_kind(&conn, asset_type_id)? {
            skipped += 1;
            warnings.push(format!(
                "'{}' skipped — '{}' already has a template ('{}')",
                template_name, asset_type_desc, existing
            ));
            continue;
        }

        let status = t["status"].as_str().unwrap_or("Draft");
        let now = chrono_now();
        conn.execute(
            "INSERT INTO mri_templates (template_name, asset_type_id, status, created_by, created_date, updated_by, updated_date)
             VALUES (?1, ?2, ?3, 'local user', ?4, 'local user', ?4)",
            rusqlite::params![template_name, asset_type_id, status, now],
        ).map_err(|e| e.to_string())?;
        let tmpl_id = conn.last_insert_rowid();

        if let Some(header_fields) = t["header_fields"].as_array() {
            for hf in header_fields {
                let label = hf["label"].as_str().unwrap_or("");
                let field_id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM header_field_catalog WHERE label = ?1",
                        [label],
                        |row| row.get(0),
                    )
                    .ok();
                if let Some(field_id) = field_id {
                    conn.execute(
                        "INSERT INTO template_header_fields (template_id, header_field_id, label_override, data_type, required, display_order, default_value)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        rusqlite::params![
                            tmpl_id, field_id, hf["label_override"].as_str(), hf["data_type"].as_str().unwrap_or("text"),
                            hf["required"].as_bool().unwrap_or(false) as i32, hf["display_order"].as_i64().unwrap_or(0), hf["default_value"].as_str()
                        ],
                    ).map_err(|e| e.to_string())?;
                } else {
                    warnings.push(format!(
                        "Header field '{}' not found, skipped for '{}'",
                        label, template_name
                    ));
                }
            }
        }

        if let Some(checklist_items) = t["checklist_items"].as_array() {
            for ci in checklist_items {
                let code = ci["code"].as_str().unwrap_or("");
                let item_id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM checklist_databank WHERE code = ?1",
                        [code],
                        |row| row.get(0),
                    )
                    .ok();
                if let Some(item_id) = item_id {
                    let section_id: Option<i64> = ci["section"].as_str().and_then(|name| {
                        conn.query_row(
                            "SELECT id FROM checklist_sections WHERE name = ?1",
                            [name],
                            |row| row.get(0),
                        )
                        .ok()
                    });
                    conn.execute(
                        "INSERT INTO template_checklist_items (template_id, checklist_item_id, section_id, severity, display_order, required)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![
                            tmpl_id, item_id, section_id, ci["severity"].as_str(),
                            ci["display_order"].as_i64().unwrap_or(0), ci["required"].as_bool().unwrap_or(false) as i32
                        ],
                    ).map_err(|e| e.to_string())?;
                } else {
                    warnings.push(format!(
                        "Checklist item '{}' not found, skipped for '{}'",
                        code, template_name
                    ));
                }
            }
        }

        if let Some(mid_fields) = t["mid_fields"].as_array() {
            for mf in mid_fields {
                let label = mf["label"].as_str().unwrap_or("");
                let field_id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM mid_field_catalog WHERE label = ?1",
                        [label],
                        |row| row.get(0),
                    )
                    .ok();
                if let Some(field_id) = field_id {
                    conn.execute(
                        "INSERT INTO template_mid_fields (template_id, mid_field_id, display_order) VALUES (?1, ?2, ?3)",
                        rusqlite::params![tmpl_id, field_id, mf["display_order"].as_i64().unwrap_or(0)],
                    ).map_err(|e| e.to_string())?;
                }
            }
        }

        if let Some(footer_fields) = t["footer_fields"].as_array() {
            for ff in footer_fields {
                let label = ff["label"].as_str().unwrap_or("");
                let field_id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM footer_field_catalog WHERE label = ?1",
                        [label],
                        |row| row.get(0),
                    )
                    .ok();
                if let Some(field_id) = field_id {
                    conn.execute(
                        "INSERT INTO template_footer_fields (template_id, footer_field_id, display_order) VALUES (?1, ?2, ?3)",
                        rusqlite::params![tmpl_id, field_id, ff["display_order"].as_i64().unwrap_or(0)],
                    ).map_err(|e| e.to_string())?;
                }
            }
        }

        added += 1;
    }

    // Templates restored as in use count as approved (same rule as at upgrade).
    conn.execute("UPDATE mri_templates SET approval = 'Approved' WHERE status = 'Active' AND approval = 'Draft'", [])
        .map_err(|e| e.to_string())?;
    let mut result = format!("{} templates restored, {} skipped", added, skipped);
    if !warnings.is_empty() {
        result.push_str(&format!(" ({} warnings)", warnings.len()));
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Full data backup: every table in the database (users, roles and permissions, asset types,
// lookups, catalogs, checklist databank, assets, templates, reports, faults, exemptions,
// tag history and so on) exported as one JSON file with the ORIGINAL row ids, so every
// relationship survives the round trip. Import is a merge: each backup row is written with
// INSERT OR REPLACE, so a row in the backup wins over a row with the same id/unique key
// already in the database. Columns are matched by name, so a backup from an older build
// still imports into a newer one. Files contain everything in the clear: keep them safe.
// ---------------------------------------------------------------------------
fn backup_value_to_json(v: rusqlite::types::Value) -> serde_json::Value {
    use rusqlite::types::Value as V;
    match v {
        V::Null => serde_json::Value::Null,
        V::Integer(i) => serde_json::json!(i),
        V::Real(f) => serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        V::Text(s) => serde_json::Value::String(s),
        V::Blob(b) => {
            let hex: String = b.iter().map(|x| format!("{:02x}", x)).collect();
            serde_json::json!({ "$blob": hex })
        }
    }
}

fn backup_json_to_value(v: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match v {
        serde_json::Value::Null => V::Null,
        serde_json::Value::Bool(b) => V::Integer(*b as i64),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => V::Integer(i),
            None => V::Real(n.as_f64().unwrap_or(0.0)),
        },
        serde_json::Value::String(s) => V::Text(s.clone()),
        serde_json::Value::Object(o) => match o.get("$blob").and_then(|h| h.as_str()) {
            Some(hex) => {
                let bytes: Vec<u8> = (0..hex.len() / 2)
                    .filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
                    .collect();
                V::Blob(bytes)
            }
            None => V::Text(v.to_string()),
        },
        serde_json::Value::Array(_) => V::Text(v.to_string()),
    }
}

fn backup_local_tables(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .map_err(|e| e.to_string())?;
    let names = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(names)
}

// FB-008: write the full backup to the file the user chose in the Save As box, and return the
// full path so the screen can say where it went. (The Save As box itself asks before replacing
// an existing file.)
#[tauri::command]
fn write_full_backup_file(path: String) -> Result<String, String> {
    let p = std::path::PathBuf::from(path.trim());
    let is_json = p.extension().and_then(|e| e.to_str()).map_or(false, |e| e.eq_ignore_ascii_case("json"));
    if !is_json || p.file_name().is_none() {
        return Err("Save the backup as a .json file.".to_string());
    }
    let json = export_full_backup()?;
    std::fs::write(&p, json.as_bytes()).map_err(|e| format!("Could not save the backup file: {}", e))?;
    Ok(p.to_string_lossy().into_owned())
}

// FB-008: open the folder of a saved backup with the file selected (.json files only).
#[tauri::command]
fn reveal_backup_file(path: String) -> Result<(), String> {
    let p = std::path::PathBuf::from(&path);
    let is_json = p.extension().and_then(|e| e.to_str()).map_or(false, |e| e.eq_ignore_ascii_case("json"));
    if !is_json || !p.is_file() {
        return Err("The backup file was not found. It may have been moved or deleted.".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", p.display()))
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let dir = p.parent().ok_or_else(|| "The backup folder was not found.".to_string())?;
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(opener).arg(dir).spawn().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn export_full_backup() -> Result<String, String> {
    let conn = get_connection()?;
    let mut tables = serde_json::Map::new();
    let mut total_rows: usize = 0;
    for table in backup_local_tables(&conn)? {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM \"{}\"", table))
            .map_err(|e| e.to_string())?;
        let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
        let col_count = columns.len();
        let rows: Vec<serde_json::Value> = stmt
            .query_map([], |row| {
                let mut out = Vec::with_capacity(col_count);
                for i in 0..col_count {
                    out.push(backup_value_to_json(row.get::<_, rusqlite::types::Value>(i)?));
                }
                Ok(serde_json::Value::Array(out))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        total_rows += rows.len();
        tables.insert(
            table,
            serde_json::json!({ "columns": columns, "rows": rows }),
        );
    }
    let backup = serde_json::json!({
        "backup_type": "full_data",
        "version": 1,
        "exported_at": chrono_now(),
        "row_count": total_rows,
        "tables": tables,
    });
    serde_json::to_string(&backup).map_err(|e| e.to_string())
}

#[tauri::command]
fn import_full_backup(backup_json: String) -> Result<String, String> {
    let backup: serde_json::Value =
        serde_json::from_str(&backup_json).map_err(|e| format!("Not a valid backup file: {}", e))?;
    if backup["backup_type"].as_str() != Some("full_data") {
        return Err("This is not a full data backup file (backup_type must be full_data)".to_string());
    }
    let tables = backup["tables"]
        .as_object()
        .ok_or("Missing 'tables' in backup file")?;

    let conn = get_connection()?;
    let local_tables = backup_local_tables(&conn)?;

    // Rows are written with their original ids in arbitrary table order, so foreign key
    // enforcement is switched off for the import and restored afterwards.
    let fk_was_on: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .unwrap_or(0);
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .map_err(|e| e.to_string())?;

    let result = (|| -> Result<(usize, usize, Vec<String>), String> {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let mut rows_written = 0usize;
        let mut tables_done = 0usize;
        let mut notes: Vec<String> = Vec::new();
        for (table, data) in tables {
            if !local_tables.contains(table) {
                notes.push(format!("table '{}' not in this build, skipped", table));
                continue;
            }
            let backup_cols: Vec<String> = data["columns"]
                .as_array()
                .ok_or(format!("Table '{}' has no columns list", table))?
                .iter()
                .filter_map(|c| c.as_str().map(|s| s.to_string()))
                .collect();
            let rows = data["rows"]
                .as_array()
                .ok_or(format!("Table '{}' has no rows list", table))?;

            let mut local_cols: Vec<String> = Vec::new();
            {
                let mut info = tx
                    .prepare(&format!("PRAGMA table_info(\"{}\")", table))
                    .map_err(|e| e.to_string())?;
                let iter = info
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(|e| e.to_string())?;
                for c in iter {
                    local_cols.push(c.map_err(|e| e.to_string())?);
                }
            }
            // (index in backup row, column name) for columns that exist on both sides
            let usable: Vec<(usize, &String)> = backup_cols
                .iter()
                .enumerate()
                .filter(|(_, c)| local_cols.contains(c))
                .collect();
            if usable.is_empty() || rows.is_empty() {
                continue;
            }
            let col_list = usable
                .iter()
                .map(|(_, c)| format!("\"{}\"", c))
                .collect::<Vec<_>>()
                .join(", ");
            let placeholders = (1..=usable.len())
                .map(|i| format!("?{}", i))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "INSERT OR REPLACE INTO \"{}\" ({}) VALUES ({})",
                table, col_list, placeholders
            );
            let mut stmt = tx.prepare(&sql).map_err(|e| e.to_string())?;
            for row in rows {
                let arr = row
                    .as_array()
                    .ok_or(format!("Bad row in table '{}'", table))?;
                let params: Vec<rusqlite::types::Value> = usable
                    .iter()
                    .map(|(i, _)| backup_json_to_value(arr.get(*i).unwrap_or(&serde_json::Value::Null)))
                    .collect();
                stmt.execute(rusqlite::params_from_iter(params.iter()))
                    .map_err(|e| format!("Table '{}': {}", table, e))?;
                rows_written += 1;
            }
            tables_done += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok((tables_done, rows_written, notes))
    })();

    if fk_was_on != 0 {
        let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    }

    let (tables_done, rows_written, notes) = result?;
    let mut msg = format!("{} rows restored across {} tables", rows_written, tables_done);
    if !notes.is_empty() {
        msg.push_str(&format!(". Notes: {}", notes.join("; ")));
    }
    Ok(msg)
}

#[tauri::command]
fn export_assets_backup() -> Result<String, String> {
    let conn = get_connection()?;

    let mut asset_stmt = conn.prepare(
        "SELECT id, asset_code, asset_description, country, service_line, active, service_asset, vehicle, mr_last_action, last_action_by, last_action_dt, asset_type_id, client FROM assets"
    ).map_err(|e| e.to_string())?;
    let assets: Vec<serde_json::Value> = asset_stmt
        .query_map([], |row| {
            let asset_type_id: Option<i64> = row.get(11)?;
            Ok(serde_json::json!({
                "asset_code": row.get::<_, String>(1)?,
                "asset_description": row.get::<_, String>(2)?,
                "country": row.get::<_, String>(3)?,
                "service_line": row.get::<_, String>(4)?,
                "active": row.get::<_, i32>(5)? != 0,
                "service_asset": row.get::<_, i32>(6)? != 0,
                "vehicle": row.get::<_, i32>(7)? != 0,
                "mr_last_action": row.get::<_, String>(8)?,
                "last_action_by": row.get::<_, String>(9)?,
                "last_action_dt": row.get::<_, String>(10)?,
                "asset_type_id": asset_type_id,
                "client": row.get::<_, String>(12)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut trigger_stmt = conn.prepare(
        "SELECT a.asset_code, t.mr_level, t.trigger_type, t.enabled, t.interval_value, t.warning_value, t.running_value, t.tally_value
         FROM maintenance_triggers t JOIN assets a ON t.asset_id = a.id"
    ).map_err(|e| e.to_string())?;
    let triggers: Vec<serde_json::Value> = trigger_stmt
        .query_map([], |row| {
            Ok(serde_json::json!({
                "asset_code": row.get::<_, String>(0)?,
                "mr_level": row.get::<_, String>(1)?,
                "trigger_type": row.get::<_, String>(2)?,
                "enabled": row.get::<_, i32>(3)? != 0,
                "interval_value": row.get::<_, i64>(4)?,
                "warning_value": row.get::<_, i64>(5)?,
                "running_value": row.get::<_, i64>(6)?,
                "tally_value": row.get::<_, i64>(7)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let backup = serde_json::json!({
        "backup_type": "assets",
        "version": 1,
        "assets": assets,
        "triggers": triggers,
    });

    serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())
}

#[tauri::command]
fn import_assets_backup(backup_json: String) -> Result<String, String> {
    let conn = get_connection()?;
    let backup: serde_json::Value =
        serde_json::from_str(&backup_json).map_err(|e| e.to_string())?;

    let assets = backup["assets"]
        .as_array()
        .ok_or("Missing 'assets' array in backup file")?;
    let triggers = backup["triggers"]
        .as_array()
        .ok_or("Missing 'triggers' array in backup file")?;

    let mut added = 0;
    let mut skipped = 0;

    for a in assets {
        let asset_code = a["asset_code"].as_str().unwrap_or("").to_string();
        if asset_code.is_empty() {
            skipped += 1;
            continue;
        }

        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM assets WHERE asset_code = ?1",
                [&asset_code],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if existing > 0 {
            skipped += 1;
            continue;
        }

        conn.execute(
            "INSERT INTO assets (asset_code, asset_description, country, service_line, active, service_asset, vehicle, mr_last_action, last_action_by, last_action_dt, asset_type_id, client)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            rusqlite::params![
                asset_code,
                a["asset_description"].as_str().unwrap_or(""),
                a["country"].as_str().unwrap_or(""),
                a["service_line"].as_str().unwrap_or(""),
                a["active"].as_bool().unwrap_or(true) as i32,
                a["service_asset"].as_bool().unwrap_or(true) as i32,
                a["vehicle"].as_bool().unwrap_or(false) as i32,
                a["mr_last_action"].as_str().unwrap_or("ENROLLMENT"),
                a["last_action_by"].as_str().unwrap_or(""),
                a["last_action_dt"].as_str().unwrap_or(""),
                a["asset_type_id"].as_i64(),
                a["client"].as_str().unwrap_or(""),
            ],
        ).map_err(|e| e.to_string())?;

        let new_asset_id = conn.last_insert_rowid();
        seed_triggers(&conn, new_asset_id)?;

        for t in triggers
            .iter()
            .filter(|t| t["asset_code"].as_str() == Some(asset_code.as_str()))
        {
            conn.execute(
                "UPDATE maintenance_triggers SET enabled = ?1, interval_value = ?2, warning_value = ?3, running_value = ?4, tally_value = ?5
                 WHERE asset_id = ?6 AND mr_level = ?7 AND trigger_type = ?8",
                rusqlite::params![
                    t["enabled"].as_bool().unwrap_or(false) as i32,
                    t["interval_value"].as_i64().unwrap_or(0),
                    t["warning_value"].as_i64().unwrap_or(0),
                    t["running_value"].as_i64().unwrap_or(0),
                    t["tally_value"].as_i64().unwrap_or(0),
                    new_asset_id,
                    t["mr_level"].as_str().unwrap_or(""),
                    t["trigger_type"].as_str().unwrap_or(""),
                ],
            ).map_err(|e| e.to_string())?;
        }

        added += 1;
    }

    Ok(format!(
        "{} assets restored, {} skipped (already existed)",
        added, skipped
    ))
}

// --- Reference data purging (skip rows still in use, report what happened) ---

#[tauri::command]
fn purge_asset_types() -> Result<String, String> {
    let conn = get_connection()?;
    let mut purged = 0;
    let mut skipped = 0;
    let mut stmt = conn
        .prepare("SELECT id FROM asset_types")
        .map_err(|e| e.to_string())?;
    let ids: Vec<i64> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    for id in ids {
        match conn.execute("DELETE FROM asset_types WHERE id = ?1", [id]) {
            Ok(_) => purged += 1,
            Err(_) => skipped += 1,
        }
    }
    Ok(format!(
        "{} asset types purged, {} skipped (still in use by assets or templates)",
        purged, skipped
    ))
}

#[tauri::command]
fn purge_checklist_sections() -> Result<String, String> {
    let conn = get_connection()?;
    let mut purged = 0;
    let mut skipped = 0;
    let mut stmt = conn
        .prepare("SELECT id FROM checklist_sections")
        .map_err(|e| e.to_string())?;
    let ids: Vec<i64> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    for id in ids {
        // Skip rows still used on an MR-I template (foreign keys are not enforced here).
        if delete_block_reason(&conn, "checklist_sections", id)?.is_some() {
            skipped += 1;
            continue;
        }
        match conn.execute("DELETE FROM checklist_sections WHERE id = ?1", [id]) {
            Ok(_) => purged += 1,
            Err(_) => skipped += 1,
        }
    }
    Ok(format!(
        "{} sections purged, {} skipped (still in use by templates)",
        purged, skipped
    ))
}

#[tauri::command]
fn purge_checklist_databank() -> Result<String, String> {
    let conn = get_connection()?;
    let mut purged = 0;
    let mut skipped = 0;
    let mut stmt = conn
        .prepare("SELECT id FROM checklist_databank")
        .map_err(|e| e.to_string())?;
    let ids: Vec<i64> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    for id in ids {
        // Skip rows still used on an MR-I template (foreign keys are not enforced here).
        if delete_block_reason(&conn, "checklist_databank", id)?.is_some() {
            skipped += 1;
            continue;
        }
        match conn.execute("DELETE FROM checklist_databank WHERE id = ?1", [id]) {
            Ok(_) => purged += 1,
            Err(_) => skipped += 1,
        }
    }
    Ok(format!(
        "{} checklist items purged, {} skipped (still in use by templates)",
        purged, skipped
    ))
}

#[tauri::command]
fn purge_lookups(criteria: Option<String>) -> Result<String, String> {
    let conn = get_connection()?;
    let count: i64 = match &criteria {
        Some(c) => conn
            .execute("DELETE FROM lookups WHERE criteria = ?1", [c])
            .map_err(|e| e.to_string())? as i64,
        None => conn
            .execute("DELETE FROM lookups", [])
            .map_err(|e| e.to_string())? as i64,
    };
    Ok(format!("{} lookup values purged", count))
}

// --- MR-I report purging (filtered by asset attributes, with preview) ---

fn build_report_filter_sql(
    asset_id: Option<i64>,
    country: &Option<String>,
    service_line: &Option<String>,
    asset_type_id: Option<i64>,
) -> (String, Vec<Box<dyn rusqlite::ToSql>>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if let Some(id) = asset_id {
        clauses.push(format!("a.id = ?{}", params.len() + 1));
        params.push(Box::new(id));
    }
    if let Some(c) = country {
        clauses.push(format!("a.country = ?{}", params.len() + 1));
        params.push(Box::new(c.clone()));
    }
    if let Some(sl) = service_line {
        clauses.push(format!("a.service_line = ?{}", params.len() + 1));
        params.push(Box::new(sl.clone()));
    }
    if let Some(atid) = asset_type_id {
        clauses.push(format!("a.asset_type_id = ?{}", params.len() + 1));
        params.push(Box::new(atid));
    }

    let where_sql = if clauses.is_empty() {
        "1=1".to_string()
    } else {
        clauses.join(" AND ")
    };
    (where_sql, params)
}

#[derive(Serialize, Deserialize)]
struct MriReportPurgeFilter {
    asset_id: Option<i64>,
    country: Option<String>,
    service_line: Option<String>,
    asset_type_id: Option<i64>,
}

#[tauri::command]
fn preview_mri_report_purge(filter: MriReportPurgeFilter) -> Result<i64, String> {
    let conn = get_connection()?;
    let (where_sql, params) = build_report_filter_sql(
        filter.asset_id,
        &filter.country,
        &filter.service_line,
        filter.asset_type_id,
    );
    // LEFT JOIN so reports whose asset no longer exists (or has a null asset_id)
    // are still counted/purgeable when no asset-specific filter is applied,
    // instead of silently surviving every purge forever.
    let sql = format!(
        "SELECT COUNT(*) FROM mri_reports r LEFT JOIN assets a ON r.asset_id = a.id WHERE {}",
        where_sql
    );
    let params_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let count: i64 = conn
        .query_row(&sql, params_refs.as_slice(), |row| row.get(0))
        .map_err(|e| e.to_string())?;
    Ok(count)
}

#[tauri::command]
fn purge_mri_reports(
    filter: MriReportPurgeFilter,
    user_id: i64,
    moc_reference: String,
    moc_approved_by: String,
) -> Result<String, String> {
    let conn = get_connection()?;
    let deleted_by = mr_delete_authority(&conn, user_id, &moc_reference, &moc_approved_by)?;
    let (where_sql, params) = build_report_filter_sql(
        filter.asset_id,
        &filter.country,
        &filter.service_line,
        filter.asset_type_id,
    );
    // LEFT JOIN so reports whose asset no longer exists (or has a null asset_id)
    // are still selected for deletion when no asset-specific filter is applied.
    let select_sql = format!(
        "SELECT r.id FROM mri_reports r LEFT JOIN assets a ON r.asset_id = a.id WHERE {}",
        where_sql
    );
    let params_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();

    let mut stmt = conn.prepare(&select_sql).map_err(|e| e.to_string())?;
    let report_ids: Vec<i64> = stmt
        .query_map(params_refs.as_slice(), |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let count = report_ids.len();
    for id in &report_ids {
        log_mr_deletion(&conn, *id, &deleted_by, &moc_reference, &moc_approved_by, "Data purging");
        // Clear any dangling carryforward links pointing INTO a report we're about to
        // delete, so a surviving fault approval never references a purged report.
        conn.execute(
            "UPDATE mri_fault_approvals SET carried_to_report_id = NULL WHERE carried_to_report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        // Fault Review data (Pending Approvals / Awaiting Confirmation / Rectification
        // Queue) is keyed off report_id and must be purged alongside the report itself,
        // or the drawer keeps showing counts for reports that no longer exist.
        conn.execute(
            "DELETE FROM mri_fault_rectifications WHERE fault_approval_id IN (SELECT id FROM mri_fault_approvals WHERE report_id = ?1)",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM mri_fault_approvals WHERE report_id = ?1", [id])
            .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM mri_report_header_values WHERE report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM mri_report_checklist_results WHERE report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM mri_checklist_action_log WHERE report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM mri_report_mid_values WHERE report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM mri_report_footer_values WHERE report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM mri_report_attachments WHERE report_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM mri_reports WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
    }

    Ok(format!(
        "{} MR-I report(s) purged, including all associated header/checklist/mid/footer/attachment data",
        count
    ))
}

#[tauri::command]
fn get_pending_checklist_item_ids(
    asset_id: i64,
    current_report_id: i64,
) -> Result<Vec<i64>, String> {
    let conn = get_connection()?;
    // Only the MOST RECENT other report's result for a checklist item decides whether
    // it carries forward -- an older Fail+Pending row must not "leak" through and
    // re-carry an item that a later report already Closed (or Passed). Without the
    // inner subquery pinning rep.id to that latest occurrence, this used to match ANY
    // historical Fail+Pending row regardless of what happened to the item since.
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT tci.checklist_item_id
         FROM mri_report_checklist_results r
         JOIN mri_reports rep ON r.report_id = rep.id
         JOIN template_checklist_items tci ON r.template_checklist_item_id = tci.id
         WHERE rep.asset_id = ?1 AND rep.id != ?2 AND r.status = 'Fail' AND r.closure_status = 'Pending'
           -- Components (e.g. Left / Right) are inspected separately: only faults from
           -- reports on the SAME component as this report carry forward into it.
           AND rep.component_id IS (SELECT component_id FROM mri_reports WHERE id = ?2)
           AND rep.id = (
               SELECT rep2.id
               FROM mri_report_checklist_results r2
               JOIN mri_reports rep2 ON r2.report_id = rep2.id
               JOIN template_checklist_items tci2 ON r2.template_checklist_item_id = tci2.id
               WHERE rep2.asset_id = ?1 AND rep2.id != ?2
                 AND rep2.component_id IS (SELECT component_id FROM mri_reports WHERE id = ?2)
                 AND tci2.checklist_item_id = tci.checklist_item_id
               ORDER BY rep2.created_date DESC, rep2.id DESC
               LIMIT 1
           )",
        )
        .map_err(|e| e.to_string())?;
    let ids: Vec<i64> = stmt
        .query_map(rusqlite::params![asset_id, current_report_id], |row| {
            row.get(0)
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(ids)
}

// Read-only history: the MOST RECENT other report's result for a checklist item, if
// that latest occurrence is Fail and hasn't been BOTH closed AND signed off (i.e. it
// keeps surfacing here unless closure_status = 'Closed' AND the source report itself
// has reached 'Approved'). A closed item on a report still in Draft/Submitted/Escalated
// is not final yet, so it still forwards. The inner subquery pins each checklist item
// to its single latest occurrence -- without it, an old Fail+Pending row would keep
// matching even after a later report Closed and Approved that same item, since it's a
// separate row that the plain WHERE clause alone can't tell is stale. This is
// intentionally query-derived rather than a stored link column -- it's always correct
// off of closure_status/report status directly, with no separate state to keep in sync
// or go stale (see the purge/orphaned-drawer-data bug from a few days ago for why a
// stored pointer would be the wrong call here).
#[derive(Serialize, Deserialize)]
struct OpenPriorIssueRow {
    id: i64,
    report_id: i64,
    checklist_description: Option<String>,
    severity: Option<String>,
    issue_details: Option<String>,
    action_taken: Option<String>,
    date_observed: Option<String>,
}

#[tauri::command]
fn get_open_prior_issues(
    asset_id: i64,
    current_report_id: i64,
) -> Result<Vec<OpenPriorIssueRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.report_id, cd.description, r.severity, r.issue_details, r.action_taken, r.date_observed
         FROM mri_report_checklist_results r
         JOIN mri_reports rep ON r.report_id = rep.id
         JOIN template_checklist_items tci ON r.template_checklist_item_id = tci.id
         LEFT JOIN checklist_databank cd ON tci.checklist_item_id = cd.id
         WHERE rep.asset_id = ?1 AND rep.id != ?2 AND r.status = 'Fail'
           AND NOT (r.closure_status = 'Closed' AND rep.status = 'Approved')
           AND rep.component_id IS (SELECT component_id FROM mri_reports WHERE id = ?2)
           AND rep.id = (
               SELECT rep2.id
               FROM mri_report_checklist_results r2
               JOIN mri_reports rep2 ON r2.report_id = rep2.id
               JOIN template_checklist_items tci2 ON r2.template_checklist_item_id = tci2.id
               WHERE rep2.asset_id = ?1 AND rep2.id != ?2
                 AND rep2.component_id IS (SELECT component_id FROM mri_reports WHERE id = ?2)
                 AND tci2.checklist_item_id = tci.checklist_item_id
               ORDER BY rep2.created_date DESC, rep2.id DESC
               LIMIT 1
           )
         ORDER BY r.date_observed DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![asset_id, current_report_id], |row| {
            Ok(OpenPriorIssueRow {
                id: row.get(0)?,
                report_id: row.get(1)?,
                checklist_description: row.get(2)?,
                severity: row.get(3)?,
                issue_details: row.get(4)?,
                action_taken: row.get(5)?,
                date_observed: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct IconSearchResult {
    icons: Vec<String>,
}

#[tauri::command]
async fn search_icons(query: String) -> Result<Vec<String>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(vec![]);
    }
    let url = format!(
        "https://api.iconify.design/search?query={}&limit=48",
        urlencoding::encode(trimmed)
    );
    let resp = reqwest::get(&url).await.map_err(|e| e.to_string())?;
    let result: IconSearchResult = resp.json().await.map_err(|e| e.to_string())?;
    Ok(result.icons)
}

#[tauri::command]
async fn fetch_icon_svg(icon_id: String) -> Result<String, String> {
    // icon_id comes as "prefix:name" from the search results
    let parts: Vec<&str> = icon_id.splitn(2, ':').collect();
    if parts.len() != 2 {
        return Err("Invalid icon id".to_string());
    }
    let url = format!("https://api.iconify.design/{}/{}.svg", parts[0], parts[1]);
    let resp = reqwest::get(&url).await.map_err(|e| e.to_string())?;
    let svg = resp.text().await.map_err(|e| e.to_string())?;
    Ok(svg)
}

#[tauri::command]
fn get_assets_with_pending_issues() -> Result<Vec<i64>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT rep.asset_id
         FROM mri_report_checklist_results r
         JOIN mri_reports rep ON r.report_id = rep.id
         WHERE r.closure_status = 'Pending' AND r.status = 'Fail'",
        )
        .map_err(|e| e.to_string())?;
    let ids: Vec<i64> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(ids)
}

// Powers the Dashboard's MR-I equipment history view: one card per asset with how many
// MR-I reports it has and its most recent report's status/date, regardless of status --
// unlike get_reports_needing_supervisor_action this deliberately includes every asset,
// even ones with zero reports, so users can see what's never been inspected too.
#[derive(Serialize, Deserialize)]
struct AssetMriHistorySummaryRow {
    asset_id: i64,
    asset_code: String,
    asset_description: Option<String>,
    report_count: i64,
    latest_status: Option<String>,
    latest_report_id: Option<i64>,
    latest_date: Option<String>,
}

// ---------------------------------------------------------------- MR-I dashboards (Task 0)
// Which units a viewer may see on the MR-I dashboards. Same rule as the Asset Registry
// (get_assets): the Maintenance Manager / FSM and the Administrator see every country; other
// users see only the countries in user_country_access (no rows = no limit).
fn mri_dashboard_restriction(conn: &Connection, viewer_user_id: Option<i64>) -> Result<Option<Vec<String>>, String> {
    match viewer_user_id {
        Some(id) => {
            let role: String = conn
                .query_row("SELECT role FROM app_users WHERE id = ?1", [id], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            // Administrator and FSM: no restriction on any MR-I dashboard.
            if role == "Administrator" || role == "Maintenance Manager / FSM" || role == REGIONAL_ROLE {
                Ok(None)
            } else {
                user_country_restriction(conn, id)
            }
        }
        None => Ok(None),
    }
}

#[derive(Serialize)]
struct MriDashboardAsset {
    id: i64,
    asset_code: String,
    asset_description: Option<String>,
    country: Option<String>,
    service_line: Option<String>,
    asset_type: Option<String>,
    active: bool,
    tag_status: Option<String>,
    tag_reason: Option<String>,
}

#[derive(Serialize)]
struct MriDashboardScope {
    /// None = the viewer may see every country.
    allowed_countries: Option<Vec<String>>,
    /// Units the viewer may see, with the fields the dashboard filters use.
    assets: Vec<MriDashboardAsset>,
}

/// Scope of the MR-I dashboards for the signed-in user: the units (and their country, service
/// line and equipment type for the filters) limited to the countries the user may see.
/// Each dashboard adds its own data on top of this list.
#[tauri::command]
fn get_mri_dashboard_scope(viewer_user_id: Option<i64>) -> Result<MriDashboardScope, String> {
    let conn = get_connection()?;
    let restriction = mri_dashboard_restriction(&conn, viewer_user_id)?;
    let mut stmt = conn
        .prepare(
            "SELECT a.id, a.asset_code, a.asset_description, a.country, a.service_line, t.description,
                    a.active, a.tag_status, a.tag_reason
             FROM assets a LEFT JOIN asset_types t ON t.id = a.asset_type_id
             ORDER BY a.asset_code",
        )
        .map_err(|e| e.to_string())?;
    let all = stmt
        .query_map([], |row| {
            Ok(MriDashboardAsset {
                id: row.get(0)?,
                asset_code: row.get(1)?,
                asset_description: row.get(2)?,
                country: row.get(3)?,
                service_line: row.get(4)?,
                asset_type: row.get(5)?,
                active: row.get::<_, Option<i64>>(6)?.unwrap_or(1) != 0,
                tag_status: row.get(7)?,
                tag_reason: row.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let assets = match &restriction {
        None => all,
        Some(allowed) => all
            .into_iter()
            .filter(|a| {
                a.country
                    .as_deref()
                    .map(|c| allowed.iter().any(|x| x.eq_ignore_ascii_case(c.trim())))
                    .unwrap_or(false)
            })
            .collect(),
    };
    Ok(MriDashboardScope { allowed_countries: restriction, assets })
}

// Dates in the database are stored as Unix seconds (chrono_now) or, in a few older rows,
// as text dates. This SQL expression turns either into Unix seconds.
macro_rules! sql_ts {
    ($col:expr) => {
        concat!(
            "CAST(CASE WHEN TRIM(COALESCE(", $col, ",'')) = '' THEN NULL WHEN ", $col,
            " NOT GLOB '*[^0-9]*' THEN ", $col, " ELSE strftime('%s', ", $col, ") END AS INTEGER)"
        )
    };
}

#[derive(Serialize)]
struct MriDashboardFault {
    result_id: i64,
    report_id: i64,
    asset_id: i64,
    component: Option<String>,
    item: Option<String>,
    original_severity: Option<String>,
    /// Severity after any reclassification.
    severity: String,
    issue_details: Option<String>,
    /// When the report with the fault was submitted (Unix seconds).
    found_at: Option<i64>,
    /// When the fault stopped counting as open on this report: closed, or carried to a later report.
    ended_at: Option<i64>,
    /// "Open", "Closed" or "Carried forward" (the same fault continues on a later report).
    state: String,
    /// Plain words: where an open fault stands, or how it was closed.
    stage: String,
}

/// One row per fault (a Fail on a submitted MR-I report) for the MR-I dashboards, limited to the
/// units the viewer may see. Closing rules follow the MR-I workflow:
///   repaired on site -> closed at submission; closed on the report itself -> closed at submission;
///   a repair (rectification) exists -> closed when the repair is verified;
///   rejected / reclassified / approved without a repair -> closed at the decision;
///   pending or provisional decision -> open;
///   otherwise (Minor faults, carry-forward decisions) -> the next inspection of the same item on
///   the same unit decides: Pass = closed then, Fail = carried forward to that report.
#[tauri::command]
fn get_mri_dashboard_faults(viewer_user_id: Option<i64>) -> Result<Vec<MriDashboardFault>, String> {
    let conn = get_connection()?;
    let restriction = mri_dashboard_restriction(&conn, viewer_user_id)?;
    let allowed = |country: &Option<String>| -> bool {
        match &restriction {
            None => true,
            Some(list) => country
                .as_deref()
                .map(|c| list.iter().any(|x| x.eq_ignore_ascii_case(c.trim())))
                .unwrap_or(false),
        }
    };

    // Every result per unit / component / item on submitted reports, to find the next inspection.
    let mut later: std::collections::HashMap<(i64, Option<i64>, i64), Vec<(i64, Option<i64>, String)>> =
        std::collections::HashMap::new();
    {
        let sql = format!(
            "SELECT r.asset_id, r.component_id, cr.template_checklist_item_id, r.id, {}, cr.status
             FROM mri_report_checklist_results cr JOIN mri_reports r ON r.id = cr.report_id
             WHERE r.status <> 'Draft' ORDER BY r.id",
            sql_ts!("r.submitted_date")
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let (a, c, i, rid, ts, st) = r.map_err(|e| e.to_string())?;
            later.entry((a, c, i)).or_default().push((rid, ts, st));
        }
    }

    let sql = format!(
        "SELECT cr.id, r.id, r.asset_id, r.component_id, tc.label, cr.template_checklist_item_id, cd.description,
                cr.severity, cr.closure_status, COALESCE(cr.repaired_on_site, 0), cr.issue_details,
                {found}, a.id, a.decision, a.new_severity, a.provisional_status, {decided},
                f.id, {verified}, ast.country
         FROM mri_report_checklist_results cr
         JOIN mri_reports r ON r.id = cr.report_id
         JOIN assets ast ON ast.id = r.asset_id
         LEFT JOIN template_components tc ON tc.id = r.component_id
         LEFT JOIN template_checklist_items tci ON tci.id = cr.template_checklist_item_id
         LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
         LEFT JOIN mri_fault_approvals a ON a.report_id = cr.report_id AND a.template_checklist_item_id = cr.template_checklist_item_id
         LEFT JOIN mri_fault_rectifications f ON f.fault_approval_id = a.id
         WHERE cr.status = 'Fail' AND r.status <> 'Draft'
         ORDER BY r.id, cr.id",
        found = sql_ts!("r.submitted_date"),
        decided = sql_ts!("a.updated_date"),
        verified = sql_ts!("f.verified_date"),
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                (
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ),
                (
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, i64>(9)? != 0,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, Option<i64>>(11)?,
                ),
                (
                    row.get::<_, Option<i64>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, Option<String>>(15)?,
                    row.get::<_, Option<i64>>(16)?,
                    row.get::<_, Option<i64>>(17)?,
                    row.get::<_, Option<i64>>(18)?,
                    row.get::<_, Option<String>>(19)?,
                ),
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for r in rows {
        let ((result_id, report_id, asset_id, component_id, component, item_id, item), (sev, closure, onsite, issue, found_at), (approval_id, decision, new_sev, provisional, decided_at, rect_id, verified_at, country)) =
            r.map_err(|e| e.to_string())?;
        if !allowed(&country) {
            continue;
        }
        let original = sev.clone().filter(|s| !s.trim().is_empty());
        let severity = new_sev
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| original.clone())
            .unwrap_or_else(|| "Minor".to_string());
        let decision = decision.unwrap_or_default();
        let provisional = provisional.as_deref() == Some("Provisional");

        // Next inspection of the same item on the same unit / component.
        let next = || -> Option<(i64, Option<i64>, String)> {
            later
                .get(&(asset_id, component_id, item_id))
                .and_then(|v| v.iter().find(|(rid, _, _)| *rid > report_id).cloned())
        };
        let by_next = || -> (Option<i64>, String, String) {
            match next() {
                Some((rid, ts, st)) if st == "Pass" => (ts, "Closed".into(), format!("Passed on the next inspection (report #{})", rid)),
                Some((rid, ts, _)) => (ts, "Carried forward".into(), format!("Carried forward to report #{}", rid)),
                None => (None, "Open".into(), "Open on the report, waiting for the next inspection".into()),
            }
        };

        let (ended_at, state, stage): (Option<i64>, String, String) = if onsite {
            (found_at, "Closed".into(), "Repaired on site".into())
        } else if approval_id.is_some() {
            if rect_id.is_some() {
                match verified_at {
                    Some(t) => (Some(t), "Closed".into(), "Repair verified".into()),
                    None => (None, "Open".into(), "Repair in progress".into()),
                }
            } else if decision == "Pending" || decision.is_empty() {
                (None, "Open".into(), "Waiting for a decision".into())
            } else if provisional {
                (None, "Open".into(), "Phone decision waiting for confirmation".into())
            } else if decision == "Carryforward" {
                by_next()
            } else {
                let how = match decision.as_str() {
                    "Rejected" => "Rejected: not a fault",
                    "Reclassified" => "Reclassified and closed",
                    _ => "Decided and closed",
                };
                (decided_at.or(found_at), "Closed".into(), how.into())
            }
        } else if closure.as_deref() == Some("Closed") {
            (found_at, "Closed".into(), "Closed on the report".into())
        } else {
            by_next()
        };

        out.push(MriDashboardFault {
            result_id,
            report_id,
            asset_id,
            component,
            item,
            original_severity: original,
            severity,
            issue_details: issue,
            found_at,
            ended_at,
            state,
            stage,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------- MR-I dashboard 5
// Everything waiting for a reviewer right now: fault decisions (Pending) and reports waiting for
// the Supervisor (to endorse, or to close). One row each, with who it is waiting for.
#[derive(Serialize)]
struct MriDashboardWaiting {
    /// "fault" = a fault decision; "report" = the Supervisor's review or close of a report.
    kind: String,
    report_id: i64,
    asset_id: i64,
    approval_id: Option<i64>,
    severity: Option<String>,
    component: Option<String>,
    item: Option<String>,
    issue_details: Option<String>,
    /// Plain words: what is waiting to happen.
    step: String,
    /// Unix seconds: since when it has been waiting.
    waiting_since: Option<i64>,
    assigned_to_user_id: Option<i64>,
    assigned_to_name: Option<String>,
    /// Who may decide when nobody is named.
    required_authority: String,
    reminders: i64,
    last_reminder_by: Option<String>,
    last_reminder_at: Option<i64>,
    submitted_by: Option<String>,
}

#[tauri::command]
fn get_mri_dashboard_waiting(viewer_user_id: Option<i64>) -> Result<Vec<MriDashboardWaiting>, String> {
    let conn = get_connection()?;
    let restriction = mri_dashboard_restriction(&conn, viewer_user_id)?;
    let allowed = |country: &Option<String>| -> bool {
        match &restriction {
            None => true,
            Some(list) => country
                .as_deref()
                .map(|c| list.iter().any(|x| x.eq_ignore_ascii_case(c.trim())))
                .unwrap_or(false),
        }
    };
    let mut out: Vec<MriDashboardWaiting> = Vec::new();

    // Fault decisions still Pending.
    let sql = format!(
        "SELECT fa.id, fa.report_id, rep.asset_id, fa.original_severity, tc.label, cd.description, r.issue_details,
                {since}, fa.assigned_to_user_id, au.name,
                (SELECT COUNT(*) FROM mri_fault_reminders rem WHERE rem.fault_approval_id = fa.id),
                (SELECT rem.sent_by_name FROM mri_fault_reminders rem WHERE rem.fault_approval_id = fa.id ORDER BY rem.id DESC LIMIT 1),
                (SELECT {rem_at} FROM mri_fault_reminders rem WHERE rem.fault_approval_id = fa.id ORDER BY rem.id DESC LIMIT 1),
                rep.submitted_by, ast.country
         FROM mri_fault_approvals fa
         JOIN mri_reports rep ON rep.id = fa.report_id
         JOIN assets ast ON ast.id = rep.asset_id
         LEFT JOIN app_users au ON au.id = fa.assigned_to_user_id
         LEFT JOIN template_components tc ON tc.id = rep.component_id
         LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
         LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
         LEFT JOIN mri_report_checklist_results r ON r.report_id = fa.report_id AND r.template_checklist_item_id = fa.template_checklist_item_id
         WHERE fa.decision = 'Pending' AND rep.status <> 'Draft'",
        since = sql_ts!("fa.created_date"),
        rem_at = sql_ts!("rem.sent_at"),
    );
    {
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let sev: Option<String> = row.get(3)?;
                let critical = sev.as_deref().map(|s| { let l = s.to_lowercase(); l.contains("crit") || l.contains("major") }).unwrap_or(false);
                Ok((
                    MriDashboardWaiting {
                        kind: "fault".into(),
                        approval_id: Some(row.get(0)?),
                        report_id: row.get(1)?,
                        asset_id: row.get(2)?,
                        severity: sev,
                        component: row.get(4)?,
                        item: row.get(5)?,
                        issue_details: row.get(6)?,
                        step: "Fault decision".into(),
                        waiting_since: row.get(7)?,
                        assigned_to_user_id: row.get(8)?,
                        assigned_to_name: row.get(9)?,
                        required_authority: if critical { "FSM / Maintenance Manager".into() } else { "Operations Coordinator / Maintenance Supervisor".into() },
                        reminders: row.get(10)?,
                        last_reminder_by: row.get(11)?,
                        last_reminder_at: row.get(12)?,
                        submitted_by: row.get(13)?,
                    },
                    row.get::<_, Option<String>>(14)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let (w, country) = r.map_err(|e| e.to_string())?;
            if allowed(&country) {
                out.push(w);
            }
        }
    }

    // Reports waiting for the Supervisor: Submitted (review), Endorsed (close), and Escalated with
    // every fault decided and confirmed (close). Same rule as the Supervisor's queue.
    let sql = format!(
        "SELECT r.id, r.asset_id, r.status, tc.label, {sub}, {appr},
                (SELECT MAX({upd}) FROM mri_fault_approvals fa WHERE fa.report_id = r.id),
                (SELECT COUNT(*) FROM mri_report_checklist_results x WHERE x.report_id = r.id AND x.status = 'Fail'),
                r.submitted_by, a.country
         FROM mri_reports r
         JOIN assets a ON a.id = r.asset_id
         LEFT JOIN template_components tc ON tc.id = r.component_id
         WHERE r.status = 'Submitted'
            OR r.status = 'Endorsed'
            OR (r.status = 'Escalated' AND NOT EXISTS (
                SELECT 1 FROM mri_fault_approvals fa
                WHERE fa.report_id = r.id AND (fa.decision = 'Pending' OR fa.provisional_status = 'Provisional')))",
        sub = sql_ts!("r.submitted_date"),
        appr = sql_ts!("r.approved_date"),
        upd = sql_ts!("fa.updated_date"),
    );
    {
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let status: String = row.get(2)?;
                let submitted: Option<i64> = row.get(4)?;
                let approved: Option<i64> = row.get(5)?;
                let last_decision: Option<i64> = row.get(6)?;
                let faults: i64 = row.get(7)?;
                let (step, since) = match status.as_str() {
                    "Submitted" => ("Supervisor review of the report".to_string(), submitted),
                    "Endorsed" => ("Supervisor to close the report".to_string(), approved.or(submitted)),
                    _ => (
                        "Supervisor to close the report (all faults decided)".to_string(),
                        [approved, last_decision, submitted].into_iter().flatten().max(),
                    ),
                };
                Ok((
                    MriDashboardWaiting {
                        kind: "report".into(),
                        report_id: row.get(0)?,
                        asset_id: row.get(1)?,
                        approval_id: None,
                        severity: None,
                        component: row.get(3)?,
                        item: None,
                        issue_details: Some(if faults == 0 { "No faults on the report".to_string() } else { format!("{} fault{} on the report", faults, if faults == 1 { "" } else { "s" }) }),
                        step,
                        waiting_since: since,
                        assigned_to_user_id: None,
                        assigned_to_name: None,
                        required_authority: "Maintenance Supervisor".into(),
                        reminders: 0,
                        last_reminder_by: None,
                        last_reminder_at: None,
                        submitted_by: row.get(8)?,
                    },
                    row.get::<_, Option<String>>(9)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let (w, country) = r.map_err(|e| e.to_string())?;
            if allowed(&country) {
                out.push(w);
            }
        }
    }
    out.sort_by_key(|w| w.waiting_since.unwrap_or(i64::MAX));
    Ok(out)
}

// ---------------------------------------------------------------- MR-I dashboards 6-13
// One call with the remaining dashboard data: reports, fault decisions, repairs, tag changes,
// MOC exemptions and maintenance triggers, limited to the units the viewer may see.
// Dates are Unix seconds (text dates are converted).
#[derive(Serialize)]
struct MriDashReport {
    id: i64,
    asset_id: i64,
    status: String,
    component: Option<String>,
    compliance_stage: Option<String>,
    created_at: Option<i64>,
    submitted_at: Option<i64>,
    submitted_by: Option<String>,
    /// Endorsed date while open; the close date once Approved.
    approved_at: Option<i64>,
    approved_by: Option<String>,
    fault_count: i64,
}

#[derive(Serialize)]
struct MriDashDecision {
    approval_id: i64,
    report_id: i64,
    asset_id: i64,
    item: Option<String>,
    original_severity: Option<String>,
    decision: String,
    new_severity: Option<String>,
    reviewer: Option<String>,
    review_method: Option<String>,
    recorded_by: Option<String>,
    provisional_status: Option<String>,
    report_submitted_at: Option<i64>,
    sent_at: Option<i64>,
    /// When the (final) decision was recorded.
    decided_at: Option<i64>,
    confirmed_by: Option<String>,
    confirmed_at: Option<i64>,
    /// Moderate decisions the Maintenance Manager / FSM must be told about.
    ack_needed: bool,
    acknowledged_by: Option<String>,
    acknowledged_at: Option<i64>,
    ack_assigned_to: Option<String>,
}

#[derive(Serialize)]
struct MriDashRepair {
    rectification_id: i64,
    approval_id: i64,
    report_id: i64,
    asset_id: i64,
    item: Option<String>,
    severity: Option<String>,
    technician: Option<String>,
    parts_status: String,
    tag_status: String,
    queued_at: Option<i64>,
    repair_at: Option<i64>,
    verified_by: Option<String>,
    verified_at: Option<i64>,
    limitations_note: Option<String>,
    awaited_part: Option<String>,
}

#[derive(Serialize)]
struct MriDashTagChange {
    asset_id: i64,
    tag_status: String,
    previous_tag_status: Option<String>,
    reason: Option<String>,
    report_id: Option<i64>,
    changed_by: Option<String>,
    changed_at: Option<i64>,
}

#[derive(Serialize)]
struct MriDashExemption {
    id: i64,
    asset_id: i64,
    moc_reference: String,
    approved_by: String,
    limitations: String,
    required_controls: String,
    return_conditions: String,
    valid_from: Option<i64>,
    valid_until: Option<i64>,
    status: String,
    revoked_at: Option<i64>,
    revoke_reason: Option<String>,
}

#[derive(Serialize)]
struct MriDashTrigger {
    asset_id: i64,
    mr_level: String,
    trigger_type: String,
    interval_value: i64,
    warning_value: i64,
    running_value: i64,
    last_reset_at: Option<i64>,
}

#[derive(Serialize)]
struct MriDashboardMore {
    reports: Vec<MriDashReport>,
    decisions: Vec<MriDashDecision>,
    repairs: Vec<MriDashRepair>,
    tag_changes: Vec<MriDashTagChange>,
    exemptions: Vec<MriDashExemption>,
    triggers: Vec<MriDashTrigger>,
}

// ---- Report details for the MR-I reports list (reports 7-15): what was filled in on each sent
// or draft report, every checklist answer (with whether it has a photo) and the on-site
// repair log. Read only; limited to the units the viewer may see, like the other dashboards.

#[derive(Serialize)]
struct MriDashFieldValue {
    report_id: i64,
    label: String,
    value: String,
}

#[derive(Serialize)]
struct MriDashResult {
    report_id: i64,
    item: Option<String>,
    section: Option<String>,
    status: String,
    severity: Option<String>,
    has_photo: bool,
}

#[derive(Serialize)]
struct MriDashOnsiteRepair {
    report_id: i64,
    asset_id: i64,
    item: Option<String>,
    severity: Option<String>,
    action_taken: Option<String>,
    repaired_by: Option<String>,
    repaired_at: Option<i64>,
}

#[derive(Serialize)]
struct MriDashboardDetails {
    header: Vec<MriDashFieldValue>,
    mid: Vec<MriDashFieldValue>,
    footer: Vec<MriDashFieldValue>,
    results: Vec<MriDashResult>,
    onsite_repairs: Vec<MriDashOnsiteRepair>,
}

fn mri_dashboard_visible_assets(conn: &Connection, viewer_user_id: Option<i64>) -> Result<std::collections::HashSet<i64>, String> {
    let restriction = mri_dashboard_restriction(conn, viewer_user_id)?;
    let mut stmt = conn.prepare("SELECT id, country FROM assets").map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut set = std::collections::HashSet::new();
    for r in rows {
        let (id, country) = r.map_err(|e| e.to_string())?;
        let ok = match &restriction {
            None => true,
            Some(list) => country
                .as_deref()
                .map(|c| list.iter().any(|x| x.eq_ignore_ascii_case(c.trim())))
                .unwrap_or(false),
        };
        if ok {
            set.insert(id);
        }
    }
    Ok(set)
}

// Rows of (report_id, asset_id, label, value) for one kind of form field.
fn mri_dash_field_values(conn: &Connection, sql: &str, visible: &std::collections::HashSet<i64>) -> Result<Vec<MriDashFieldValue>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for r in rows {
        let (report_id, asset_id, label, value) = r.map_err(|e| e.to_string())?;
        if visible.contains(&asset_id) {
            out.push(MriDashFieldValue { report_id, label: label.unwrap_or_default(), value: value.unwrap_or_default() });
        }
    }
    Ok(out)
}

#[tauri::command]
fn get_mri_dashboard_details(viewer_user_id: Option<i64>) -> Result<MriDashboardDetails, String> {
    let conn = get_connection()?;
    let visible = mri_dashboard_visible_assets(&conn, viewer_user_id)?;
    let header = mri_dash_field_values(
        &conn,
        "SELECT v.report_id, r.asset_id, COALESCE(NULLIF(TRIM(t.label_override), ''), c.label), v.value
         FROM mri_report_header_values v
         JOIN mri_reports r ON r.id = v.report_id
         JOIN template_header_fields t ON t.id = v.template_header_field_id
         JOIN header_field_catalog c ON c.id = t.header_field_id",
        &visible,
    )?;
    let mid = mri_dash_field_values(
        &conn,
        "SELECT v.report_id, r.asset_id, c.label, v.value
         FROM mri_report_mid_values v
         JOIN mri_reports r ON r.id = v.report_id
         JOIN template_mid_fields t ON t.id = v.template_mid_field_id
         JOIN mid_field_catalog c ON c.id = t.mid_field_id",
        &visible,
    )?;
    let footer = mri_dash_field_values(
        &conn,
        "SELECT v.report_id, r.asset_id, c.label, v.value
         FROM mri_report_footer_values v
         JOIN mri_reports r ON r.id = v.report_id
         JOIN template_footer_fields t ON t.id = v.template_footer_field_id
         JOIN footer_field_catalog c ON c.id = t.footer_field_id",
        &visible,
    )?;
    let mut results = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT x.report_id, r.asset_id, cd.description, cs.name, COALESCE(x.status, ''), x.severity,
                        EXISTS(SELECT 1 FROM mri_report_attachments a WHERE a.report_id = x.report_id AND a.template_checklist_item_id = x.template_checklist_item_id)
                 FROM mri_report_checklist_results x
                 JOIN mri_reports r ON r.id = x.report_id
                 LEFT JOIN template_checklist_items tci ON tci.id = x.template_checklist_item_id
                 LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
                 LEFT JOIN checklist_sections cs ON cs.id = tci.section_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(1)?,
                    MriDashResult {
                        report_id: row.get(0)?,
                        item: row.get(2)?,
                        section: row.get(3)?,
                        status: row.get(4)?,
                        severity: row.get(5)?,
                        has_photo: row.get::<_, i64>(6)? != 0,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let (asset_id, res) = r.map_err(|e| e.to_string())?;
            if visible.contains(&asset_id) {
                results.push(res);
            }
        }
    }
    let mut onsite_repairs = Vec::new();
    {
        let sql = format!(
            "SELECT o.report_id, r.asset_id, cd.description, o.severity, o.action_taken, o.repaired_by, {ra}
             FROM mri_onsite_repair_log o
             JOIN mri_reports r ON r.id = o.report_id
             LEFT JOIN template_checklist_items tci ON tci.id = o.template_checklist_item_id
             LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
             ORDER BY o.id",
            ra = sql_ts!("o.repaired_at"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(MriDashOnsiteRepair {
                    report_id: row.get(0)?,
                    asset_id: row.get(1)?,
                    item: row.get(2)?,
                    severity: row.get(3)?,
                    action_taken: row.get(4)?,
                    repaired_by: row.get(5)?,
                    repaired_at: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                onsite_repairs.push(r);
            }
        }
    }
    Ok(MriDashboardDetails { header, mid, footer, results, onsite_repairs })
}

#[tauri::command]
fn get_mri_dashboard_more(viewer_user_id: Option<i64>) -> Result<MriDashboardMore, String> {
    let conn = get_connection()?;
    let restriction = mri_dashboard_restriction(&conn, viewer_user_id)?;
    // Units the viewer may see.
    let visible: std::collections::HashSet<i64> = {
        let mut stmt = conn.prepare("SELECT id, country FROM assets").map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut set = std::collections::HashSet::new();
        for r in rows {
            let (id, country) = r.map_err(|e| e.to_string())?;
            let ok = match &restriction {
                None => true,
                Some(list) => country
                    .as_deref()
                    .map(|c| list.iter().any(|x| x.eq_ignore_ascii_case(c.trim())))
                    .unwrap_or(false),
            };
            if ok {
                set.insert(id);
            }
        }
        set
    };

    let mut out = MriDashboardMore {
        reports: vec![],
        decisions: vec![],
        repairs: vec![],
        tag_changes: vec![],
        exemptions: vec![],
        triggers: vec![],
    };

    // Reports
    {
        let sql = format!(
            "SELECT r.id, r.asset_id, r.status, tc.label, {c}, {s}, r.submitted_by, {a}, r.approved_by,
                    (SELECT COUNT(*) FROM mri_report_checklist_results x WHERE x.report_id = r.id AND x.status = 'Fail')
             FROM mri_reports r LEFT JOIN template_components tc ON tc.id = r.component_id ORDER BY r.id",
            c = sql_ts!("r.created_date"),
            s = sql_ts!("r.submitted_date"),
            a = sql_ts!("r.approved_date"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(MriDashReport {
                    id: row.get(0)?,
                    asset_id: row.get(1)?,
                    status: row.get(2)?,
                    component: row.get(3)?,
                    compliance_stage: None,
                    created_at: row.get(4)?,
                    submitted_at: row.get(5)?,
                    submitted_by: row.get(6)?,
                    approved_at: row.get(7)?,
                    approved_by: row.get(8)?,
                    fault_count: row.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let mut r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                r.compliance_stage = get_compliance_stage(&conn, r.id);
                out.reports.push(r);
            }
        }
    }

    // Fault decisions (escalated faults only; the others never needed a decision)
    {
        let sql = format!(
            "SELECT fa.id, fa.report_id, rep.asset_id, cd.description, fa.original_severity, fa.decision, fa.new_severity,
                    fa.reviewer, fa.review_method, fa.recorded_by, fa.provisional_status,
                    {sub}, {sent},
                    (SELECT MAX({logged}) FROM mri_fault_decision_log l WHERE l.fault_approval_id = fa.id AND l.action <> 'Escalated'),
                    {upd}, fa.confirmed_by, {conf}, fa.acknowledged_by, {ack}, au.name
             FROM mri_fault_approvals fa
             JOIN mri_reports rep ON rep.id = fa.report_id
             LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
             LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
             LEFT JOIN app_users au ON au.id = fa.acknowledgment_assigned_to_user_id
             WHERE rep.status <> 'Draft' ORDER BY fa.id",
            sub = sql_ts!("rep.submitted_date"),
            sent = sql_ts!("fa.created_date"),
            logged = sql_ts!("l.logged_at"),
            upd = sql_ts!("fa.updated_date"),
            conf = sql_ts!("fa.confirmed_date"),
            ack = sql_ts!("fa.acknowledged_date"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let decision: String = row.get(5)?;
                let original: Option<String> = row.get(4)?;
                let logged: Option<i64> = row.get(13)?;
                let updated: Option<i64> = row.get(14)?;
                let decided_at = if decision == "Pending" { None } else { logged.or(updated) };
                let ack_needed = original.as_deref() == Some("Moderate")
                    && matches!(decision.as_str(), "Approved" | "Reclassified" | "Rejected");
                Ok(MriDashDecision {
                    approval_id: row.get(0)?,
                    report_id: row.get(1)?,
                    asset_id: row.get(2)?,
                    item: row.get(3)?,
                    original_severity: original,
                    decision,
                    new_severity: row.get(6)?,
                    reviewer: row.get(7)?,
                    review_method: row.get(8)?,
                    recorded_by: row.get(9)?,
                    provisional_status: row.get(10)?,
                    report_submitted_at: row.get(11)?,
                    sent_at: row.get(12)?,
                    decided_at,
                    confirmed_by: row.get(15)?,
                    confirmed_at: row.get(16)?,
                    ack_needed,
                    acknowledged_by: row.get(17)?,
                    acknowledged_at: row.get(18)?,
                    ack_assigned_to: row.get(19)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                out.decisions.push(r);
            }
        }
    }

    // Repairs (rectifications of faults that left the unit Red-Tagged)
    {
        let sql = format!(
            "SELECT f.id, fa.id, fa.report_id, rep.asset_id, cd.description, COALESCE(fa.new_severity, fa.original_severity),
                    f.assigned_technician, COALESCE(f.parts_status, ''), COALESCE(f.tag_status, ''), {q}, {rd}, f.verified_by, {vd}, f.limitations_note, f.awaited_part
             FROM mri_fault_rectifications f
             JOIN mri_fault_approvals fa ON fa.id = f.fault_approval_id
             JOIN mri_reports rep ON rep.id = fa.report_id
             LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
             LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
             ORDER BY f.id",
            q = sql_ts!("f.created_date"),
            rd = sql_ts!("f.repair_date"),
            vd = sql_ts!("f.verified_date"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(MriDashRepair {
                    rectification_id: row.get(0)?,
                    approval_id: row.get(1)?,
                    report_id: row.get(2)?,
                    asset_id: row.get(3)?,
                    item: row.get(4)?,
                    severity: row.get(5)?,
                    technician: row.get(6)?,
                    parts_status: row.get(7)?,
                    tag_status: row.get(8)?,
                    queued_at: row.get(9)?,
                    repair_at: row.get(10)?,
                    verified_by: row.get(11)?,
                    verified_at: row.get(12)?,
                    limitations_note: row.get(13)?,
                    awaited_part: row.get(14)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                out.repairs.push(r);
            }
        }
    }

    // Tag changes
    {
        let sql = format!(
            "SELECT asset_id, COALESCE(tag_status, ''), previous_tag_status, reason, report_id, changed_by, {c}
             FROM asset_tag_history ORDER BY asset_id, {c}, id",
            c = sql_ts!("changed_at"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(MriDashTagChange {
                    asset_id: row.get(0)?,
                    tag_status: row.get(1)?,
                    previous_tag_status: row.get(2)?,
                    reason: row.get(3)?,
                    report_id: row.get(4)?,
                    changed_by: row.get(5)?,
                    changed_at: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                out.tag_changes.push(r);
            }
        }
    }

    // MOC exemptions
    {
        let sql = format!(
            "SELECT id, asset_id, COALESCE(moc_reference, ''), COALESCE(approved_by, ''), COALESCE(limitations, ''),
                    COALESCE(required_controls, ''), COALESCE(return_conditions, ''), {f}, {u}, COALESCE(status, ''), {r}, revoke_reason
             FROM asset_moc_exemptions ORDER BY id",
            f = sql_ts!("valid_from"),
            u = sql_ts!("valid_until"),
            r = sql_ts!("revoked_at"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(MriDashExemption {
                    id: row.get(0)?,
                    asset_id: row.get(1)?,
                    moc_reference: row.get(2)?,
                    approved_by: row.get(3)?,
                    limitations: row.get(4)?,
                    required_controls: row.get(5)?,
                    return_conditions: row.get(6)?,
                    valid_from: row.get(7)?,
                    valid_until: row.get(8)?,
                    status: row.get(9)?,
                    revoked_at: row.get(10)?,
                    revoke_reason: row.get(11)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                out.exemptions.push(r);
            }
        }
    }

    // Maintenance triggers (enabled only)
    {
        let sql = format!(
            "SELECT asset_id, mr_level, trigger_type, interval_value, warning_value, running_value, {r}
             FROM maintenance_triggers WHERE enabled = 1 ORDER BY asset_id, mr_level, trigger_type",
            r = sql_ts!("last_reset_date"),
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(MriDashTrigger {
                    asset_id: row.get(0)?,
                    mr_level: row.get(1)?,
                    trigger_type: row.get(2)?,
                    interval_value: row.get(3)?,
                    warning_value: row.get(4)?,
                    running_value: row.get(5)?,
                    last_reset_at: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for r in rows {
            let r = r.map_err(|e| e.to_string())?;
            if visible.contains(&r.asset_id) {
                out.triggers.push(r);
            }
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------- Beta trial (25 days per computer)
// A beta build stops working 25 days after it is FIRST opened on a computer. The period is kept per
// installed build (app version + the installed program's date), so installing a newer beta starts a
// new 25 days and keeps all data. Production builds are compiled without the "beta-trial" feature.
// Clock guard: the latest date MMS has seen is remembered; a clock set back by more than a day
// counts as expired, so the trial cannot be stretched by changing the Windows date.
#[cfg(feature = "beta-trial")]
const TRIAL_DAYS: Option<i64> = Some(25);
#[cfg(not(feature = "beta-trial"))]
const TRIAL_DAYS: Option<i64> = None;

#[derive(Serialize)]
struct TrialStatus {
    enabled: bool,
    days: i64,
    first_use: Option<i64>,
    expires_at: Option<i64>,
    days_left: Option<i64>,
    expired: bool,
    clock_back: bool,
    build: String,
}

#[tauri::command]
fn get_trial_status(app: tauri::AppHandle) -> Result<TrialStatus, String> {
    #[allow(unused_imports)]
    use tauri::Manager;
    let Some(days) = TRIAL_DAYS else {
        return Ok(TrialStatus { enabled: false, days: 0, first_use: None, expires_at: None, days_left: None, expired: false, clock_back: false, build: String::new() });
    };
    // Developer runs (cargo tauri dev) have NO trial, so day-to-day development is never locked.
    // To test it on purpose, start the dev run with MMS_TRIAL_DAYS set, e.g. MMS_TRIAL_DAYS=0 shows
    // the "ended" screen at once and MMS_TRIAL_DAYS=3 shows the red countdown.
    // Installed (release) builds always use the real 25 days and ignore MMS_TRIAL_DAYS.
    let days: i64 = if cfg!(debug_assertions) {
        match std::env::var("MMS_TRIAL_DAYS").ok().and_then(|v| v.trim().parse().ok()) {
            Some(d) => d,
            None => {
                return Ok(TrialStatus { enabled: false, days: 0, first_use: None, expires_at: None, days_left: None, expired: false, clock_back: false, build: String::new() });
            }
        }
    } else {
        days
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs() as i64;
    let exe_time = std::env::current_exe()
        .ok()
        .and_then(|p| p.metadata().ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let build = format!("{}-{}", app.package_info().version, exe_time);

    let conn = get_connection()?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS app_trial (build_key TEXT PRIMARY KEY, first_use INTEGER NOT NULL, last_seen INTEGER NOT NULL)",
        [],
    )
    .map_err(|e| e.to_string())?;
    let latest_seen: Option<i64> = conn
        .query_row("SELECT MAX(last_seen) FROM app_trial", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let clock_back = latest_seen.map(|l| now + 86_400 < l).unwrap_or(false);

    let first_use: i64 = match conn
        .query_row("SELECT first_use FROM app_trial WHERE build_key = ?1", [&build], |row| row.get(0))
    {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            // A clock set back must not start a fresh period either.
            let start = latest_seen.map(|l| l.max(now)).unwrap_or(now);
            conn.execute("INSERT INTO app_trial (build_key, first_use, last_seen) VALUES (?1, ?2, ?3)", rusqlite::params![build, start, now])
                .map_err(|e| e.to_string())?;
            start
        }
        Err(e) => return Err(e.to_string()),
    };
    if !clock_back {
        conn.execute("UPDATE app_trial SET last_seen = MAX(last_seen, ?1) WHERE build_key = ?2", rusqlite::params![now, build])
            .map_err(|e| e.to_string())?;
    }
    let expires_at = first_use + days * 86_400;
    let left_secs = expires_at - now;
    Ok(TrialStatus {
        enabled: true,
        days,
        first_use: Some(first_use),
        expires_at: Some(expires_at),
        days_left: Some(if left_secs <= 0 { 0 } else { (left_secs + 86_399) / 86_400 }),
        expired: clock_back || now >= expires_at,
        clock_back,
        build,
    })
}

#[tauri::command]
fn get_assets_with_mri_history_summary() -> Result<Vec<AssetMriHistorySummaryRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT a.id, a.asset_code, a.asset_description,
                (SELECT COUNT(*) FROM mri_reports r WHERE r.asset_id = a.id) AS report_count,
                lr.status, lr.id, lr.created_date
         FROM assets a
         LEFT JOIN mri_reports lr ON lr.id = (
             SELECT id FROM mri_reports WHERE asset_id = a.id ORDER BY id DESC LIMIT 1
         )
         ORDER BY a.asset_code",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(AssetMriHistorySummaryRow {
                asset_id: row.get(0)?,
                asset_code: row.get(1)?,
                asset_description: row.get(2)?,
                report_count: row.get(3)?,
                latest_status: row.get(4)?,
                latest_report_id: row.get(5)?,
                latest_date: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

// The full MR-I report history for one asset, across every status (Draft through
// Approved) -- unlike the Reports to Review / My Reports queues, which only surface
// reports still needing action. Newest first.
#[derive(Serialize, Deserialize)]
struct MriHistoryRow {
    id: i64,
    status: String,
    submitted_by: Option<String>,
    submitted_date: Option<String>,
    approved_by: Option<String>,
    approved_date: Option<String>,
    created_date: String,
    issue_count: i64,
    km_reading: Option<f64>,
    oh_reading: Option<f64>,
    eh_reading: Option<f64>,
    key_issues: Vec<String>,
    compliance_stage: Option<String>,
    component_label: Option<String>,
}

#[tauri::command]
fn get_asset_mri_history(asset_id: i64) -> Result<Vec<MriHistoryRow>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.status, r.submitted_by, r.submitted_date, r.approved_by, r.approved_date, r.created_date,
                (SELECT COUNT(*) FROM mri_report_checklist_results WHERE report_id = r.id AND status = 'Fail') AS issue_count,
                c.label
         FROM mri_reports r
         LEFT JOIN template_components c ON c.id = r.component_id
         WHERE r.asset_id = ?1
         ORDER BY r.id DESC",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query_map([asset_id], |row| {
            Ok(MriHistoryRow {
                id: row.get(0)?,
                status: row.get(1)?,
                submitted_by: row.get(2)?,
                submitted_date: row.get(3)?,
                approved_by: row.get(4)?,
                approved_date: row.get(5)?,
                created_date: row.get(6)?,
                issue_count: row.get(7)?,
                km_reading: None,
                oh_reading: None,
                eh_reading: None,
                key_issues: Vec::new(),
                compliance_stage: None,
                component_label: row.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);

    // Non-blocking: fill in whichever readings each report actually recorded, same
    // Post-Job-preferred/Pre-Job-fallback rule used for the KM trigger sync.
    for row in rows.iter_mut() {
        row.km_reading = parse_numeric_reading(
            get_mid_field_value(&conn, row.id, "Distance Travelled Post-Job (KM)")
                .or_else(|| get_mid_field_value(&conn, row.id, "Distance Travelled Pre-Job (KM)")),
        );
        row.oh_reading = parse_numeric_reading(get_header_field_value(&conn, row.id, "Job Operating Hours"));
        row.eh_reading = parse_numeric_reading(get_header_field_value(&conn, row.id, "Engine Hours (This Report)"));
        row.key_issues = get_key_issues_for_report(&conn, row.id);
        row.compliance_stage = get_compliance_stage(&conn, row.id);
    }

    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct AppUser {
    id: i64,
    name: String,
    email: String,
    role: String,
    active: bool,
    created_date: String,
    updated_date: String,
}

#[tauri::command]
fn get_app_users() -> Result<Vec<AppUser>, String> {
    let conn = get_connection()?;
    let mut stmt = conn.prepare(
        "SELECT id, name, email, role, active, created_date, updated_date FROM app_users ORDER BY name"
    ).map_err(|e| e.to_string())?;
    let users = stmt
        .query_map([], |row| {
            Ok(AppUser {
                id: row.get(0)?,
                name: row.get(1)?,
                email: row.get(2)?,
                role: row.get(3)?,
                active: row.get::<_, i32>(4)? != 0,
                created_date: row.get(5)?,
                updated_date: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(users)
}

// Empties the user table only: users, their permission overrides and their country scoping.
// Role defaults, assets, templates, reports and faults are left alone (names stored on
// reports stay as text; fault assignees that pointed at a deleted user simply become unset
// in the UI). The app then shows the create-first-Administrator screen.
#[tauri::command]
fn clear_all_users() -> Result<String, String> {
    let conn = get_connection()?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let overrides = tx
        .execute("DELETE FROM user_permission_overrides", [])
        .map_err(|e| e.to_string())?;
    let countries = tx
        .execute("DELETE FROM user_country_access", [])
        .map_err(|e| e.to_string())?;
    let users = tx
        .execute("DELETE FROM app_users", [])
        .map_err(|e| e.to_string())?;
    let _ = tx.execute("DELETE FROM sqlite_sequence WHERE name = 'app_users'", []);
    tx.commit().map_err(|e| e.to_string())?;
    Ok(format!(
        "{} users cleared ({} permission overrides, {} country rows)",
        users, overrides, countries
    ))
}

#[derive(Serialize, Deserialize)]
struct NewAppUser {
    name: String,
    email: String,
    role: String,
}

#[tauri::command]
fn create_app_user(user: NewAppUser) -> Result<String, String> {
    let conn = get_connection()?;
    let name = user.name.trim();
    let email = user.email.trim();
    if name.is_empty() || email.is_empty() {
        return Err("Name and email cannot be empty".to_string());
    }
    let existing: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM app_users WHERE email = ?1",
            [email],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if existing > 0 {
        return Err(format!("A user with email '{}' already exists", email));
    }
    let now = chrono_now();
    conn.execute(
        "INSERT INTO app_users (name, email, role, active, created_date, updated_date) VALUES (?1, ?2, ?3, 1, ?4, ?4)",
        rusqlite::params![name, email, user.role, now],
    ).map_err(|e| e.to_string())?;
    Ok("User created".to_string())
}

#[tauri::command]
fn update_app_user(
    id: i64,
    name: String,
    email: String,
    role: String,
    active: bool,
) -> Result<String, String> {
    let conn = get_connection()?;
    let name = name.trim();
    let email = email.trim();
    if name.is_empty() || email.is_empty() {
        return Err("Name and email cannot be empty".to_string());
    }
    let now = chrono_now();
    conn.execute(
        "UPDATE app_users SET name = ?1, email = ?2, role = ?3, active = ?4, updated_date = ?5 WHERE id = ?6",
        rusqlite::params![name, email, role, active as i32, now, id],
    ).map_err(|e| e.to_string())?;
    Ok("User updated".to_string())
}

#[tauri::command]
fn delete_app_user(id: i64) -> Result<String, String> {
    let conn = get_connection()?;
    conn.execute(
        "DELETE FROM user_permission_overrides WHERE user_id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM app_users WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok("User deleted".to_string())
}

#[derive(Serialize, Deserialize)]
struct Permission {
    id: i64,
    code: String,
    label: String,
    category: String,
}

#[tauri::command]
fn get_permissions() -> Result<Vec<Permission>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT id, code, label, category FROM permissions ORDER BY category, label")
        .map_err(|e| e.to_string())?;
    let perms = stmt
        .query_map([], |row| {
            Ok(Permission {
                id: row.get(0)?,
                code: row.get(1)?,
                label: row.get(2)?,
                category: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(perms)
}

#[tauri::command]
fn get_role_permissions(role: String) -> Result<Vec<String>, String> {
    let conn = get_connection()?;
    if role == ADMIN_ROLE {
        grant_administrator_everything(&conn)?;
    }
    let mut stmt = conn
        .prepare("SELECT permission_code FROM role_permissions WHERE role = ?1")
        .map_err(|e| e.to_string())?;
    let codes = stmt
        .query_map([role], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(codes)
}

#[tauri::command]
fn set_role_permission(
    role: String,
    permission_code: String,
    granted: bool,
) -> Result<String, String> {
    let conn = get_connection()?;
    if role == ADMIN_ROLE {
        return Err("The Administrator always has every permission, so its switches can't be changed.".to_string());
    }
    if granted {
        conn.execute(
            "INSERT OR IGNORE INTO role_permissions (role, permission_code) VALUES (?1, ?2)",
            rusqlite::params![role, permission_code],
        )
        .map_err(|e| e.to_string())?;
    } else {
        conn.execute(
            "DELETE FROM role_permissions WHERE role = ?1 AND permission_code = ?2",
            rusqlite::params![role, permission_code],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok("Role permission updated".to_string())
}

#[derive(Serialize, Deserialize)]
struct UserOverride {
    permission_code: String,
    granted: bool,
}

#[tauri::command]
fn get_user_overrides(user_id: i64) -> Result<Vec<UserOverride>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(
            "SELECT permission_code, granted FROM user_permission_overrides WHERE user_id = ?1",
        )
        .map_err(|e| e.to_string())?;
    let overrides = stmt
        .query_map([user_id], |row| {
            Ok(UserOverride {
                permission_code: row.get(0)?,
                granted: row.get::<_, i32>(1)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(overrides)
}

#[tauri::command]
fn set_user_override(
    user_id: i64,
    permission_code: String,
    granted: Option<bool>,
) -> Result<String, String> {
    let conn = get_connection()?;
    if is_administrator(&conn, user_id) {
        return Err("The Administrator always has every permission, so single switches can't be changed for this user.".to_string());
    }
    match granted {
        Some(g) => {
            conn.execute(
                "INSERT INTO user_permission_overrides (user_id, permission_code, granted) VALUES (?1, ?2, ?3)
                 ON CONFLICT(user_id, permission_code) DO UPDATE SET granted = excluded.granted",
                rusqlite::params![user_id, permission_code, g as i32],
            ).map_err(|e| e.to_string())?;
        }
        None => {
            // Clearing the override means "revert to role default"
            conn.execute(
                "DELETE FROM user_permission_overrides WHERE user_id = ?1 AND permission_code = ?2",
                rusqlite::params![user_id, permission_code],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok("User override updated".to_string())
}

// Countries this user is restricted to. An empty result means unrestricted (sees every
// country) -- callers should treat "no rows" and "role is Administrator" identically.
#[tauri::command]
fn get_user_country_access(user_id: i64) -> Result<Vec<String>, String> {
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare("SELECT country FROM user_country_access WHERE user_id = ?1 ORDER BY country")
        .map_err(|e| e.to_string())?;
    let countries = stmt
        .query_map([user_id], |row| row.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<String>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(countries)
}

// Replaces the full set of countries a user is restricted to. Administrator can't be scoped
// at all (always unrestricted); Operator and Job Supervisor may have at most one country at
// a time; Maintenance Supervisor and Maintenance Manager / FSM may have any number.
#[tauri::command]
fn set_user_country_access(user_id: i64, countries: Vec<String>) -> Result<String, String> {
    let conn = get_connection()?;
    let role: String = conn
        .query_row(
            "SELECT role FROM app_users WHERE id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if role == "Administrator" {
        return Err("Administrator is always unrestricted and cannot be scoped by country".to_string());
    }
    if (role == "Operator" || role == "Job Supervisor") && countries.len() > 1 {
        return Err(format!("{} can only be assigned a single country at a time", role));
    }
    conn.execute("DELETE FROM user_country_access WHERE user_id = ?1", [user_id])
        .map_err(|e| e.to_string())?;
    for country in &countries {
        conn.execute(
            "INSERT INTO user_country_access (user_id, country) VALUES (?1, ?2)",
            rusqlite::params![user_id, country],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok("Country access updated".to_string())
}

#[tauri::command]
fn get_effective_permissions(user_id: i64) -> Result<Vec<String>, String> {
    let conn = get_connection()?;
    let role: String = conn
        .query_row(
            "SELECT role FROM app_users WHERE id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if role == ADMIN_ROLE {
        let mut all = conn.prepare("SELECT code FROM permissions").map_err(|e| e.to_string())?;
        let codes = all
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        return Ok(codes);
    }

    let mut stmt = conn
        .prepare("SELECT permission_code FROM role_permissions WHERE role = ?1")
        .map_err(|e| e.to_string())?;
    let mut effective: std::collections::HashSet<String> = stmt
        .query_map([&role], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<std::collections::HashSet<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut override_stmt = conn
        .prepare(
            "SELECT permission_code, granted FROM user_permission_overrides WHERE user_id = ?1",
        )
        .map_err(|e| e.to_string())?;
    let overrides: Vec<(String, bool)> = override_stmt
        .query_map([user_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)? != 0))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    for (code, granted) in overrides {
        if granted {
            effective.insert(code);
        } else {
            effective.remove(&code);
        }
    }

    Ok(effective.into_iter().collect())
}

/// The Data Browser is view only: rows cannot be edited or deleted through it.
/// The update/delete commands stay registered but refuse every call.
const DATA_BROWSER_READ_ONLY: bool = true;

#[tauri::command]
fn get_browsable_tables() -> Vec<String> {
    BROWSABLE_TABLES.iter().map(|s| s.to_string()).collect()
}

#[tauri::command]
fn get_table_columns(table_name: String) -> Result<Vec<String>, String> {
    if !BROWSABLE_TABLES.contains(&table_name.as_str()) {
        return Err("Unknown table".to_string());
    }
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({})", table_name))
        .map_err(|e| e.to_string())?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(cols)
}

#[tauri::command]
fn get_table_rows(table_name: String) -> Result<Vec<serde_json::Value>, String> {
    if !BROWSABLE_TABLES.contains(&table_name.as_str()) {
        return Err("Unknown table".to_string());
    }
    let conn = get_connection()?;
    let mut stmt = conn
        .prepare(&format!("SELECT * FROM {}", table_name))
        .map_err(|e| e.to_string())?;
    let col_count = stmt.column_count();
    let col_names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();

    let rows = stmt
        .query_map([], |row| {
            let mut map = serde_json::Map::new();
            for i in 0..col_count {
                let val = row.get_ref(i)?;
                map.insert(col_names[i].clone(), sqlite_value_to_json(val));
            }
            Ok(serde_json::Value::Object(map))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    Ok(rows)
}

#[tauri::command]
fn update_table_row(
    table_name: String,
    id: i64,
    values: serde_json::Map<String, serde_json::Value>,
) -> Result<String, String> {
    if DATA_BROWSER_READ_ONLY {
        return Err("The Data Browser is view only: records cannot be changed here.".to_string());
    }
    if !BROWSABLE_TABLES.contains(&table_name.as_str()) {
        return Err("Unknown table".to_string());
    }
    let conn = get_connection()?;

    let set_clause: Vec<String> = values
        .keys()
        .filter(|k| k.as_str() != "id")
        .enumerate()
        .map(|(i, k)| format!("{} = ?{}", k, i + 1))
        .collect();
    if set_clause.is_empty() {
        return Err("No fields to update".to_string());
    }

    let sql = format!(
        "UPDATE {} SET {} WHERE id = ?{}",
        table_name,
        set_clause.join(", "),
        set_clause.len() + 1
    );

    let mut params: Vec<Box<dyn rusqlite::ToSql>> = values
        .iter()
        .filter(|(k, _)| k.as_str() != "id")
        .map(|(_, v)| -> Box<dyn rusqlite::ToSql> {
            match v {
                serde_json::Value::Null => Box::new(None::<String>),
                serde_json::Value::Bool(b) => Box::new(*b as i32),
                serde_json::Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        Box::new(i)
                    } else {
                        Box::new(n.as_f64().unwrap_or(0.0))
                    }
                }
                serde_json::Value::String(s) => Box::new(s.clone()),
                _ => Box::new(None::<String>),
            }
        })
        .collect();
    params.push(Box::new(id));

    let params_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();

    conn.execute(&sql, params_refs.as_slice())
        .map_err(|e| e.to_string())?;
    Ok("Row updated".to_string())
}

#[tauri::command]
fn delete_table_row(table_name: String, id: i64) -> Result<String, String> {
    if DATA_BROWSER_READ_ONLY {
        return Err("The Data Browser is view only: records cannot be changed here.".to_string());
    }
    if !BROWSABLE_TABLES.contains(&table_name.as_str()) {
        return Err("Unknown table".to_string());
    }
    let conn = get_connection()?;
    if let Some(reason) = delete_block_reason(&conn, &table_name, id)? {
        return Err(reason);
    }
    conn.execute(&format!("DELETE FROM {} WHERE id = ?1", table_name), [id])
        .map_err(|e| e.to_string())?;
    Ok("Row deleted".to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // FB-008: the Windows Save As box for the full backup.
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            mail::get_email_sender_settings,
            mail::save_email_sender_settings,
            mail::remove_email_sender_secret,
            mail::get_mail_mode,
            mail::set_mail_mode,
            mail::send_test_connection_email,
            mail::get_outbox,
            mail::retry_outbox_email,
            mail::cancel_outbox_email,
            mail::set_outbox_paused,
            mail::get_test_email_events,
            mail::send_admin_test_email,
            create_asset,
            get_assets,
            update_asset,
            delete_asset,
            get_asset_triggers,
            update_trigger,
            reset_trigger_running_values,
            clean_slate_mri,
            get_checklist_items,
            create_checklist_item,
            update_checklist_item,
            delete_checklist_item,
            bulk_create_checklist_items,
            get_asset_types,
            create_asset_type,
            update_asset_type,
            delete_asset_type,
            bulk_create_asset_types,
            get_checklist_sections,
            create_checklist_section,
            update_checklist_section,
            delete_checklist_section,
            bulk_create_checklist_sections,
            get_header_fields,
            add_header_field,
            get_mid_fields,
            add_mid_field,
            get_footer_fields,
            add_footer_field,
            get_mri_templates,
            create_mri_template,
            update_mri_template_status,
            rename_mri_template,
            delete_mri_template,
            get_template_header_fields,
            add_template_header_field,
            remove_template_header_field,
            update_template_header_field,
            get_template_checklist_items,
            add_template_checklist_item,
            remove_template_checklist_item,
            update_template_checklist_item,
            get_template_drawing,
            set_template_drawing,
            delete_template_drawing,
            get_template_drawing_hotspots,
            create_hotspot,
            update_hotspot,
            delete_hotspot,
            set_hotspot_checklist_items,
            get_template_mid_fields,
            add_template_mid_field,
            remove_template_mid_field,
            get_template_footer_fields,
            add_template_footer_field,
            remove_template_footer_field,
            get_browsable_tables,
            get_table_columns,
            get_table_rows,
            update_table_row,
            delete_table_row,
            get_mri_reports,
            get_mri_report,
            get_report_flow,
            get_asset_flow,
            create_mri_report,
            delete_mri_report,
            submit_mri_report,
            set_mri_report_status,
            get_mri_report_header_values,
            set_mri_report_header_value,
            get_mri_report_checklist_results,
            set_mri_report_checklist_result,
            get_mri_checklist_history,
            add_mri_checklist_action,
            get_mri_checklist_actions,
            get_mri_checklist_action_history,
            get_mri_report_mid_values,
            set_mri_report_mid_value,
            get_mri_report_footer_values,
            set_mri_report_footer_value,
            get_mri_report_attachments,
            add_mri_report_attachment,
            delete_mri_report_attachment,
            get_lookup_criteria,
            get_lookups,
            create_lookup,
            update_lookup,
            delete_lookup,
            bulk_create_lookups,
            rename_lookup_criteria,
            delete_lookup_criteria,
            get_previous_engine_hours,
            get_previous_compliance_stage,
            delete_last_mri_report,
            export_assets_backup,
            export_full_backup,
            get_asset_type_usage,
            copy_mri_template,
            write_full_backup_file,
            reveal_backup_file,
            import_full_backup,
            import_assets_backup,
            export_mri_templates_backup,
            import_mri_templates_backup,
            purge_asset_types,
            purge_checklist_sections,
            purge_checklist_databank,
            purge_lookups,
            preview_mri_report_purge,
            purge_mri_reports,
            get_pending_checklist_item_ids,
            get_open_prior_issues,
            search_icons,
            fetch_icon_svg,
            get_assets_with_pending_issues,
            get_assets_with_mri_history_summary,
            get_mri_dashboard_scope,
            get_mri_dashboard_faults,
            get_mri_dashboard_waiting,
            get_mri_dashboard_more,
            get_mri_dashboard_details,
            get_mri_report_edit_log,
            get_mri_report_tag,
            get_mri_template_approval_log,
            submit_mri_template,
            endorse_mri_template,
            reject_mri_template,
            approve_mri_template,
            create_mri_template_revision,
            get_my_template_tasks,
            get_my_report_change_notices,
            mark_report_changes_seen,
            get_mri_report_deletion_log,
            get_my_repair_assignments,
            get_mri_other_faults,
            add_mri_other_fault,
            delete_mri_other_fault,
            mark_repair_assignments_seen,
            get_trial_status,
            get_asset_mri_history,
            get_app_users,
            create_app_user,
            update_app_user,
            delete_app_user,
            clear_all_users,
            get_permissions,
            get_role_permissions,
            set_role_permission,
            get_user_overrides,
            set_user_override,
            get_user_country_access,
            set_user_country_access,
            get_effective_permissions,
            get_mri_fault_approvals,
            ensure_mri_fault_approval,
            endorse_mri_report,
            close_mri_report,
            review_and_close_mri_report,
            get_reports_needing_supervisor_action,
            get_reports_awaiting_cost,
            set_mri_report_cost,
            get_my_open_mri_reports,
            set_mri_fault_approval_decision,
            get_pending_mri_fault_approvals,
            confirm_provisional_approval,
            get_provisional_mri_fault_approvals,
            get_mri_fault_rectifications,
            get_pending_mri_fault_rectifications,
            get_asset_tag_history,
            create_moc_exemption,
            revoke_moc_exemption,
            get_moc_exemptions,
            get_template_components,
            get_all_template_components,
            create_template_component,
            rename_template_component,
            set_template_component_active,
            delete_template_component,
            update_mri_fault_rectification,
            verify_mri_fault_rectification,
            get_carried_forward_faults,
            get_assignable_mri_reviewers,
            send_fault_reminder,
            get_mri_fault_decision_log,
            get_last_post_job_info,
            create_mri_report_from_last_post_job,
            get_standby_prejob_reminders,
            record_equipment_limitations,
            set_open_job_numbers,
            check_job_number,
            set_job_number_verification,
            get_job_number_flags,
            get_mri_fault_decisions_pending_acknowledgment,
            acknowledge_mri_fault_decision,
            diag::diag_write_log,
            diag::diag_log_folder,
            diag::diag_open_log_folder,
            diag::diag_read_log_tail,
            diag::diag_system_info,
            diag::diag_check_data,
            diag::diag_export_report,
            diag::diag_session_start,
            diag::diag_session_history,
            diag::diag_build_bundle,
            diag::diag_bundle_preview,
            diag::diag_show_bundle,
            diag::diag_open_bundle,
            diag::diag_bundle_part,
            diag::diag_close_bundle
        ])
        .setup(|app| {
            // Decide where the database lives before any command opens it.
            let path = resolve_db_path(app.handle())?;
            let _ = DB_PATH.set(path);
            // Log folder, panic hook (support tools).
            diag::init(app.handle());
            // Email outbox worker (step 28): sends Queued emails while MMS is open.
            mail::start_outbox_worker();
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, event| {
            // A clean exit removes the session marker, so the next start knows MMS closed properly.
            if let tauri::RunEvent::Exit = event {
                diag::session_end();
            }
        });
}
