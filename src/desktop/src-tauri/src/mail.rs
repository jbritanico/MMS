// Email notifications (Part 1): helpers for the email_outbox table.
//
// dedupe_key: every queued email gets a key built from the event, the record and the
// step that triggered it. email_outbox.dedupe_key is UNIQUE, so if the same action is
// saved twice (double click, retry after a crash) the second insert is ignored and the
// email is never sent twice.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Key for an email caused by a workflow event, for example
/// dedupe_key("report-submitted", "mri_report", "123", "") -> "report-submitted:mri_report:123".
/// `step` tells repeats of the same event apart when they are legitimate, for example
/// the reminder number or the new status ("reminder:fault:45:3").
pub fn dedupe_key(event: &str, record_type: &str, record_id: &str, step: &str) -> String {
    let mut parts: Vec<String> = vec![clean(event), clean(record_type), clean(record_id)];
    let step = clean(step);
    if !step.is_empty() {
        parts.push(step);
    }
    parts.join(":")
}

/// Key for an email sent by hand (Test email screen). Each Send click gets a new key, so
/// two deliberate test sends are both kept, while one click is still queued only once.
pub fn manual_key(kind: &str, user_id: i64) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("manual:{}:{}:{}-{}", clean(kind), user_id, nanos, n)
}

/// Lower-case, trimmed, with ':' and whitespace replaced so parts cannot run together.
fn clean(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c == ':' || c.is_whitespace() { '-' } else { c })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Email sender settings (step 25): Administration -> Email sender, Administrator only.
//
// Tenant ID, client ID and sender address are not secret and are kept in email_settings.
// The client secret is kept only in Windows Credential Manager (per Windows account),
// under the name below. It is never returned to the screen, never logged, and never in
// the MMS database, backups or support bundles. The screen calls save without going
// through the logged IPC wrapper, so the secret is not written to the command log either.
// ---------------------------------------------------------------------------------------

const KEYRING_SERVICE: &str = "MMS Mailer";
const KEYRING_ACCOUNT: &str = "tenant2-client-secret";
/// The only mailbox MMS may send as (tenant 2). Exchange RBAC enforces the same limit.
pub const SENDER_DOMAIN: &str = "sprint-hq.com";

#[derive(serde::Serialize)]
pub struct EmailSenderSettings {
    pub tenant_id: String,
    pub client_id: String,
    pub sender: String,
    pub secret_saved: bool,
    pub secret_saved_at: Option<String>,
    pub secret_note: Option<String>,
}

fn read_setting(conn: &rusqlite::Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM email_settings WHERE key = ?1", [key], |r| r.get::<_, String>(0))
        .ok()
}

fn write_setting(conn: &rusqlite::Connection, key: &str, value: &str, user_id: i64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO email_settings (key, value, updated_at, updated_by_user_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at, updated_by_user_id = excluded.updated_by_user_id",
        rusqlite::params![key, value, crate::chrono_now(), user_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn secret_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|_| "Windows Credential Manager could not be opened on this PC.".to_string())
}

/// True if a secret is stored for this Windows account. Never returns the value.
fn secret_present() -> bool {
    match secret_entry() {
        Ok(e) => e.get_password().map(|v| !v.is_empty()).unwrap_or(false),
        Err(_) => false,
    }
}

/// The secret, for the mail client only (step 26). Never send this to the screen or a log.
pub fn read_client_secret() -> Result<String, String> {
    secret_entry()?
        .get_password()
        .map_err(|_| "No email secret is saved on this PC. Ask IT to enter it in Administration -> Email sender.".to_string())
}

fn require_admin(conn: &rusqlite::Connection, user_id: i64) -> Result<(), String> {
    if crate::is_administrator(conn, user_id) {
        Ok(())
    } else {
        Err("Only the Administrator can view or change the email sender settings.".to_string())
    }
}

/// 8-4-4-4-12 hexadecimal, as Entra shows tenant and client IDs.
pub fn is_guid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    parts.len() == 5
        && parts.iter().zip(lens.iter()).all(|(p, n)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A plain address on the tenant 2 sender domain, for example mms@sprint-hq.com.
pub fn is_valid_sender(s: &str) -> bool {
    let s = s.trim().to_lowercase();
    match s.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && domain == SENDER_DOMAIN
                && local.chars().all(|c| c.is_ascii_alphanumeric() || ".-_+".contains(c))
        }
        None => false,
    }
}

/// Rough shape check so a pasted ID or a half-copied value is not saved as the secret.
pub fn looks_like_client_secret(s: &str) -> bool {
    s.len() >= 20 && s.len() <= 200 && !s.chars().any(|c| c.is_whitespace()) && !is_guid(s)
}

#[tauri::command]
pub fn get_email_sender_settings(user_id: i64) -> Result<EmailSenderSettings, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let saved_at = read_setting(&conn, "secret_saved_at");
    let present = secret_present();
    let note = match (present, saved_at.is_some()) {
        (false, true) => Some("A secret was saved on another Windows account or PC, but none is saved for this Windows account. Enter it again here.".to_string()),
        _ => None,
    };
    Ok(EmailSenderSettings {
        tenant_id: read_setting(&conn, "tenant_id").unwrap_or_default(),
        client_id: read_setting(&conn, "client_id").unwrap_or_default(),
        sender: read_setting(&conn, "sender").unwrap_or_else(|| format!("mms@{}", SENDER_DOMAIN)),
        secret_saved: present,
        secret_saved_at: if present { saved_at } else { None },
        secret_note: note,
    })
}

#[tauri::command]
pub fn save_email_sender_settings(
    user_id: i64,
    tenant_id: String,
    client_id: String,
    sender: String,
    secret: Option<String>,
) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let tenant_id = tenant_id.trim().to_lowercase();
    let client_id = client_id.trim().to_lowercase();
    let sender = sender.trim().to_lowercase();
    if !is_guid(&tenant_id) {
        return Err("The Directory (tenant) ID should look like 747f1eb7-c0f1-41ba-ba34-90f55deaaf88. Copy it from the Runbook.".to_string());
    }
    if !is_guid(&client_id) {
        return Err("The Application (client) ID should look like b5ff28c2-636f-4741-baea-fdd06048181d. Copy it from the Runbook.".to_string());
    }
    if tenant_id == client_id {
        return Err("The tenant ID and client ID are the same. One of them was pasted twice.".to_string());
    }
    if !is_valid_sender(&sender) {
        return Err(format!("The sender must be an address on {}, for example mms@{}.", SENDER_DOMAIN, SENDER_DOMAIN));
    }
    let secret = secret.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(ref value) = secret {
        if !looks_like_client_secret(value) {
            return Err("That does not look like a client secret. Paste the secret Value (not the Secret ID) from the vault.".to_string());
        }
    }
    write_setting(&conn, "tenant_id", &tenant_id, user_id)?;
    write_setting(&conn, "client_id", &client_id, user_id)?;
    write_setting(&conn, "sender", &sender, user_id)?;
    // A changed secret (or IDs) must take effect at once, not after the cached sign-in expires.
    clear_token();
    match secret {
        Some(value) => {
            secret_entry()?
                .set_password(&value)
                .map_err(|_| "The secret could not be saved to Windows Credential Manager.".to_string())?;
            write_setting(&conn, "secret_saved_at", &crate::chrono_now(), user_id)?;
            Ok("Email sender settings and secret saved.".to_string())
        }
        None => Ok("Email sender settings saved. The secret was not changed.".to_string()),
    }
}

#[tauri::command]
pub fn remove_email_sender_secret(user_id: i64) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    match secret_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => {}
        Err(_) => return Err("The secret could not be removed from Windows Credential Manager.".to_string()),
    }
    let _ = conn.execute("DELETE FROM email_settings WHERE key = 'secret_saved_at'", []);
    // Without the secret, nothing may still be sent with the sign-in cached before.
    clear_token();
    Ok("The secret was removed from this Windows account. MMS cannot send emails until it is entered again.".to_string())
}

// ---------------------------------------------------------------------------------------
// Mail client (step 26): tenant 2 token with client credentials, then Graph sendMail.
//
// The token is kept in memory only, until 5 minutes before it expires. Neither the token
// nor the secret is ever put in an error message, a log line or the outbox.
// Sending rights come from Exchange RBAC for Applications in tenant 2 (MMS Mailer may send
// only as mms@sprint-hq.com); the app has no Graph permission in Entra.
// ---------------------------------------------------------------------------------------

/// One email ready to go. Addresses are final (Mail mode already applied by the worker).
#[derive(Debug, Clone)]
pub struct OutgoingEmail {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
}

/// Why a send failed. `retryable` tells the outbox worker whether to try again later.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SendError {
    pub retryable: bool,
    pub retry_after_secs: Option<u64>,
    pub message: String,
}

impl SendError {
    fn fatal(msg: impl Into<String>) -> Self {
        SendError { retryable: false, retry_after_secs: None, message: msg.into() }
    }
    fn retry(msg: impl Into<String>, after: Option<u64>) -> Self {
        SendError { retryable: true, retry_after_secs: after, message: msg.into() }
    }
}

struct SenderConfig {
    tenant_id: String,
    client_id: String,
    sender: String,
}

struct CachedToken {
    for_app: String,
    value: String,
    expires_at: std::time::Instant,
}

static TOKEN: std::sync::Mutex<Option<CachedToken>> = std::sync::Mutex::new(None);

fn load_sender_config() -> Result<SenderConfig, SendError> {
    // The database lock is released at the end of this function, before any network call.
    let conn = crate::get_connection().map_err(|_| SendError::retry("The MMS database is busy.", Some(30)))?;
    let tenant_id = read_setting(&conn, "tenant_id").unwrap_or_default();
    let client_id = read_setting(&conn, "client_id").unwrap_or_default();
    let sender = read_setting(&conn, "sender").unwrap_or_default();
    if !is_guid(&tenant_id) || !is_guid(&client_id) || !is_valid_sender(&sender) {
        return Err(SendError::fatal("Email sender settings are missing. Ask IT to fill in Administration -> Email sender."));
    }
    Ok(SenderConfig { tenant_id, client_id, sender })
}

fn cached_token(app: &str) -> Option<String> {
    let guard = TOKEN.lock().ok()?;
    let t = guard.as_ref()?;
    let margin = std::time::Duration::from_secs(300);
    if t.for_app == app && std::time::Instant::now() + margin < t.expires_at {
        Some(t.value.clone())
    } else {
        None
    }
}

/// Forget the cached token, for example after Graph answers 401.
pub fn clear_token() {
    if let Ok(mut g) = TOKEN.lock() {
        *g = None;
    }
}

/// 429 and 5xx are worth retrying; other 4xx mean something needs fixing.
pub fn is_retryable_status(status: u16) -> bool {
    status == 429 || status == 408 || (500..=599).contains(&status)
}

/// Retry-After as seconds (Graph sends whole seconds). Capped at one hour.
pub fn parse_retry_after(value: Option<&str>) -> Option<u64> {
    value?.trim().parse::<u64>().ok().map(|s| s.min(3600))
}

/// Short, safe summary of an error body from Microsoft: only the "error"/"code" and the
/// first line of the description, never the whole body.
fn summarize_error(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let code = v.pointer("/error/code").and_then(|x| x.as_str())
        .or_else(|| v.get("error").and_then(|x| x.as_str()))
        .unwrap_or("unknown");
    let desc = v.pointer("/error/message").and_then(|x| x.as_str())
        .or_else(|| v.get("error_description").and_then(|x| x.as_str()))
        .unwrap_or("");
    let first: String = desc.lines().next().unwrap_or("").chars().take(200).collect();
    if first.is_empty() { code.to_string() } else { format!("{}: {}", code, first) }
}

fn recipients_json(list: &[String]) -> serde_json::Value {
    serde_json::Value::Array(
        list.iter()
            .map(|a| serde_json::json!({ "emailAddress": { "address": a } }))
            .collect(),
    )
}

/// The Graph sendMail request body. Plain text, saved to the sender's Sent Items.
pub fn send_mail_payload(email: &OutgoingEmail) -> serde_json::Value {
    let mut message = serde_json::json!({
        "subject": email.subject,
        "body": { "contentType": "Text", "content": email.body },
        "toRecipients": recipients_json(&email.to),
    });
    if !email.cc.is_empty() {
        message["ccRecipients"] = recipients_json(&email.cc);
    }
    if !email.bcc.is_empty() {
        message["bccRecipients"] = recipients_json(&email.bcc);
    }
    serde_json::json!({ "message": message, "saveToSentItems": true })
}

async fn get_token(client: &reqwest::Client, cfg: &SenderConfig) -> Result<String, SendError> {
    let app = format!("{}/{}", cfg.tenant_id, cfg.client_id);
    if let Some(t) = cached_token(&app) {
        return Ok(t);
    }
    let secret = read_client_secret().map_err(SendError::fatal)?;
    let url = format!("https://login.microsoftonline.com/{}/oauth2/v2.0/token", cfg.tenant_id);
    let form = [
        ("client_id", cfg.client_id.as_str()),
        ("client_secret", secret.as_str()),
        ("scope", "https://graph.microsoft.com/.default"),
        ("grant_type", "client_credentials"),
    ];
    let resp = client
        .post(&url)
        .form(&form)
        .send()
        .await
        .map_err(|_| SendError::retry("Could not reach Microsoft sign-in (offline?).", None))?;
    let status = resp.status().as_u16();
    let retry_after = parse_retry_after(resp.headers().get("retry-after").and_then(|h| h.to_str().ok()));
    let body = resp.text().await.unwrap_or_default();
    if status != 200 {
        let why = summarize_error(&body);
        return Err(if is_retryable_status(status) {
            SendError::retry(format!("Microsoft sign-in is busy ({}).", status), retry_after)
        } else {
            SendError::fatal(format!("Microsoft sign-in refused the app ({}). Check the IDs and the secret in Administration -> Email sender. {}", status, why))
        });
    }
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| SendError::retry("Unexpected answer from Microsoft sign-in.", None))?;
    let token = v.get("access_token").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let expires_in = v.get("expires_in").and_then(|x| x.as_u64()).unwrap_or(3599);
    if token.is_empty() {
        return Err(SendError::retry("Microsoft sign-in returned no token.", None));
    }
    if let Ok(mut g) = TOKEN.lock() {
        *g = Some(CachedToken {
            for_app: app,
            value: token.clone(),
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(expires_in),
        });
    }
    Ok(token)
}

/// Send one email as the configured sender. Ok(()) means Graph accepted it (202).
pub async fn send_email(email: &OutgoingEmail) -> Result<(), SendError> {
    if email.to.is_empty() && email.cc.is_empty() && email.bcc.is_empty() {
        return Err(SendError::fatal("The email has no recipients."));
    }
    let cfg = load_sender_config()?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| SendError::retry("Could not start the network client.", None))?;
    let token = get_token(&client, &cfg).await?;
    let url = format!("https://graph.microsoft.com/v1.0/users/{}/sendMail", urlencoding::encode(&cfg.sender));
    let resp = client
        .post(&url)
        .bearer_auth(&token)
        .json(&send_mail_payload(email))
        .send()
        .await
        .map_err(|_| SendError::retry("Could not reach Microsoft Graph (offline?).", None))?;
    let status = resp.status().as_u16();
    if status == 202 || status == 200 {
        return Ok(());
    }
    let retry_after = parse_retry_after(resp.headers().get("retry-after").and_then(|h| h.to_str().ok()));
    let why = summarize_error(&resp.text().await.unwrap_or_default());
    if status == 401 {
        clear_token();
        return Err(SendError::retry(format!("Microsoft Graph did not accept the sign-in (401); will sign in again. {}", why), Some(60)));
    }
    if status == 403 {
        return Err(SendError::fatal(format!("Tenant 2 refused to send as {} (403). Check the Exchange RBAC role assignment for MMS Mailer (Runbook). {}", cfg.sender, why)));
    }
    if is_retryable_status(status) {
        return Err(SendError::retry(format!("Microsoft Graph is busy ({}).", status), retry_after));
    }
    Err(SendError::fatal(format!("Microsoft Graph refused the email ({}). {}", status, why)))
}

// ---------------------------------------------------------------------------------------
// Mail mode (step 27): who really receives each email.
//   Dry run    - nothing is sent; the outbox shows what would have been.
//   Redirect   - (beta) only the tester who triggered the email receives it, marked [TEST],
//                with the real recipients listed at the top of the body.
//   Allow-list - (pilot) real emails, but only to addresses on the pilot list.
//   Live       - normal sending.
// In every mode, addresses outside the allowed domains are refused.
// New installs start in Redirect. Every change is logged in email_mode_log.
// ---------------------------------------------------------------------------------------

/// Domains MMS may send to (decided at step 11, 27 Nov 2026).
pub const ALLOWED_DOMAINS: [&str; 4] = ["sprint-ae.com", "sprint-iq.com", "sprint-pk.com", "albinalisprint-ksa.com"];
pub const MAIL_MODES: [&str; 4] = ["Dry run", "Redirect", "Allow-list", "Live"];
pub const DEFAULT_MAIL_MODE: &str = "Redirect";

/// Marker on every email sent while MMS 2.0 is being tested: every mode except Live, and
/// every email from the Test email / Send test email buttons (decided 4 Dec 2026).
pub const TEST_TAG: &str = "[TEST MESSAGE FROM MMS 2.0]";
pub const TEST_LINE: &str = "TEST MESSAGE FROM MMS 2.0 - sent while MMS 2.0 is being tested. Please ignore it if it does not concern you.";

/// Adds the test marker to the subject and a first line to the body (once).
pub fn mark_test(subject: &str, body: &str) -> (String, String) {
    let subj = if subject.starts_with(TEST_TAG) { subject.to_string() } else { format!("{} {}", TEST_TAG, subject) };
    let bod = if body.starts_with(TEST_LINE) { body.to_string() } else { format!("{}\n\n{}", TEST_LINE, body) };
    (subj, bod)
}

/// A plain address on one of the allowed domains.
pub fn is_allowed_recipient(addr: &str) -> bool {
    let a = addr.trim().to_lowercase();
    match a.rsplit_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !local.contains('@')
                && !a.chars().any(|c| c.is_whitespace() || c == ',' || c == ';' || c == '<' || c == '>')
                && ALLOWED_DOMAINS.contains(&domain)
        }
        None => false,
    }
}

/// What the outbox should do with one email after Mail mode is applied.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeDecision {
    /// "Queued", "Dry run", "Check needed" or "Not on pilot list".
    pub status: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    /// Real recipients when they were replaced or removed; None when unchanged.
    pub would_have_gone_to: Option<String>,
    pub note: Option<String>,
}

fn norm_list(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in v {
        let a = a.trim().to_lowercase();
        if !a.is_empty() && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

fn describe(to: &[String], cc: &[String], bcc: &[String]) -> String {
    let mut parts = vec![format!("To: {}", if to.is_empty() { "-".to_string() } else { to.join(", ") })];
    if !cc.is_empty() { parts.push(format!("Cc: {}", cc.join(", "))); }
    if !bcc.is_empty() { parts.push(format!("Bcc: {}", bcc.join(", "))); }
    parts.join("; ")
}

/// Apply the mail mode to an automatic (workflow) email.
/// `tester` is the MMS user who caused the email (used by Redirect).
pub fn apply_mail_mode(
    mode: &str,
    to: &[String],
    cc: &[String],
    bcc: &[String],
    subject: &str,
    body: &str,
    tester: Option<&str>,
    pilot_list: &[String],
) -> ModeDecision {
    let (to, cc, bcc) = (norm_list(to), norm_list(cc), norm_list(bcc));
    let real = describe(&to, &cc, &bcc);
    let keep = |v: &Vec<String>| v.iter().filter(|a| is_allowed_recipient(a)).cloned().collect::<Vec<_>>();
    let refused: Vec<String> = to.iter().chain(cc.iter()).chain(bcc.iter())
        .filter(|a| !is_allowed_recipient(a)).cloned().collect();
    let refused_note = if refused.is_empty() { None } else { Some(format!("Refused (not an allowed domain): {}", refused.join(", "))) };
    let (ato, acc, abcc) = (keep(&to), keep(&cc), keep(&bcc));
    // Every mode except Live is a test: mark subject and body.
    let (tsubj, tbody) = mark_test(subject, body);
    let (subject, body) = if mode == "Live" { (subject, body) } else { (tsubj.as_str(), tbody.as_str()) };
    let base = |status: &str, t: Vec<String>, c: Vec<String>, b: Vec<String>, subj: String, bod: String, whgt: Option<String>, note: Option<String>| ModeDecision {
        status: status.to_string(), to: t, cc: c, bcc: b, subject: subj, body: bod, would_have_gone_to: whgt, note,
    };

    match mode {
        "Dry run" => base("Dry run", ato, acc, abcc, subject.to_string(), body.to_string(), None, refused_note),
        "Live" => {
            if ato.is_empty() && acc.is_empty() && abcc.is_empty() {
                return base("Check needed", vec![], vec![], vec![], subject.to_string(), body.to_string(), Some(real), refused_note.or(Some("No recipients.".into())));
            }
            let whgt = if refused.is_empty() { None } else { Some(real) };
            base("Queued", ato, acc, abcc, subject.to_string(), body.to_string(), whgt, refused_note)
        }
        "Allow-list" => {
            let pilot = norm_list(pilot_list);
            let on = |v: &Vec<String>| v.iter().filter(|a| pilot.contains(a)).cloned().collect::<Vec<_>>();
            let (pto, pcc, pbcc) = (on(&ato), on(&acc), on(&abcc));
            let removed: Vec<String> = ato.iter().chain(acc.iter()).chain(abcc.iter()).filter(|a| !pilot.contains(a)).cloned().collect();
            let mut notes: Vec<String> = Vec::new();
            if let Some(n) = refused_note { notes.push(n); }
            if !removed.is_empty() { notes.push(format!("Not on pilot list: {}", removed.join(", "))); }
            let note = if notes.is_empty() { None } else { Some(notes.join(" | ")) };
            if pto.is_empty() && pcc.is_empty() && pbcc.is_empty() {
                return base("Not on pilot list", vec![], vec![], vec![], subject.to_string(), body.to_string(), Some(real), note);
            }
            let whgt = if removed.is_empty() && refused.is_empty() { None } else { Some(real) };
            base("Queued", pto, pcc, pbcc, subject.to_string(), body.to_string(), whgt, note)
        }
        // Redirect, and any unknown value (fails safe).
        _ => {
            let subj = subject.to_string();
            let bod = match body.strip_prefix(TEST_LINE) {
                Some(rest) => format!("{}\n\nWould have gone to: {}{}", TEST_LINE, real, rest),
                None => format!("Would have gone to: {}\n\n{}", real, body),
            };
            match tester.map(|t| t.trim().to_lowercase()) {
                Some(t) if is_allowed_recipient(&t) => base("Queued", vec![t], vec![], vec![], subj, bod, Some(real), refused_note),
                Some(t) => base("Check needed", vec![], vec![], vec![], subj, bod, Some(real),
                    Some(format!("Redirect: the tester's email ({}) is not on an allowed domain.", if t.is_empty() { "empty" } else { t.as_str() }))),
                None => base("Check needed", vec![], vec![], vec![], subj, bod, Some(real),
                    Some("Redirect: no tester is known for this email.".into())),
            }
        }
    }
}

#[derive(serde::Serialize)]
pub struct MailModeSettings {
    pub mode: String,
    pub pilot_list: Vec<String>,
    pub changed_at: Option<String>,
    pub allowed_domains: Vec<String>,
}

/// Current mode (Redirect if never set or unknown).
pub fn current_mail_mode(conn: &rusqlite::Connection) -> String {
    read_setting(conn, "mail_mode")
        .filter(|m| MAIL_MODES.contains(&m.as_str()))
        .unwrap_or_else(|| DEFAULT_MAIL_MODE.to_string())
}

pub fn current_pilot_list(conn: &rusqlite::Connection) -> Vec<String> {
    read_setting(conn, "pilot_list")
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default()
}

#[tauri::command]
pub fn get_mail_mode(user_id: i64) -> Result<MailModeSettings, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let changed_at = conn
        .query_row("SELECT updated_at FROM email_settings WHERE key = 'mail_mode'", [], |r| r.get::<_, String>(0))
        .ok();
    Ok(MailModeSettings {
        mode: current_mail_mode(&conn),
        pilot_list: current_pilot_list(&conn),
        changed_at,
        allowed_domains: ALLOWED_DOMAINS.iter().map(|d| d.to_string()).collect(),
    })
}

#[tauri::command]
pub fn set_mail_mode(user_id: i64, mode: String, pilot_list: Vec<String>) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    if !MAIL_MODES.contains(&mode.as_str()) {
        return Err("Unknown mail mode.".to_string());
    }
    let pilot = norm_list(&pilot_list);
    if let Some(bad) = pilot.iter().find(|a| !is_allowed_recipient(a)) {
        return Err(format!("{} is not on an allowed domain, so it cannot be on the pilot list.", bad));
    }
    let old_mode = current_mail_mode(&conn);
    let old_pilot = current_pilot_list(&conn);
    let pilot_json = serde_json::to_string(&pilot).map_err(|e| e.to_string())?;
    if old_mode != mode {
        write_setting(&conn, "mail_mode", &mode, user_id)?;
    }
    if old_pilot != pilot {
        write_setting(&conn, "pilot_list", &pilot_json, user_id)?;
    }
    if old_mode != mode || old_pilot != pilot {
        conn.execute(
            "INSERT INTO email_mode_log (changed_at, changed_by_user_id, old_mode, new_mode, pilot_list) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![crate::chrono_now(), user_id, old_mode, mode, pilot_json],
        )
        .map_err(|e| e.to_string())?;
        elog("INFO", format!("EMAIL mail mode {} -> {}, pilot list {} ({}) (user {})", old_mode, mode, pilot.len(), domains(&pilot), user_id));
    }
    Ok(format!("Mail mode is now {}.", mode))
}

// ---------------------------------------------------------------------------------------
// Outbox worker (step 28): sends Queued emails one at a time while MMS is open.
//
// Every 20 seconds it takes the oldest Queued email that is due, marks it Sending, releases
// the database, calls Microsoft, then records Sent, Queued (retry later) or Failed.
// Back-off: Microsoft's Retry-After when given, else 1, 2, 4 ... minutes, capped at 1 hour.
// After MAX_ATTEMPTS tries it stops and shows Failed (Retry is on the Outbox screen).
// If MMS closed during a send, the email cannot be known to be sent or not, so at the next
// start it is held as "Check needed" for the Administrator (decision A7), never re-sent
// automatically. "Pause outbox" (email_settings outbox_paused = 1) stops all sending.
// ---------------------------------------------------------------------------------------

pub const MAX_ATTEMPTS: i64 = 8;
const WORKER_INTERVAL_SECS: u64 = 20;

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// What to record after one attempt. `attempts` already includes this attempt.
#[derive(Debug, PartialEq)]
pub struct AttemptOutcome {
    pub status: &'static str,
    pub next_attempt_at: Option<i64>,
    pub last_error: Option<String>,
}

pub fn outcome_after_attempt(attempts: i64, result: &Result<(), SendError>, now: i64) -> AttemptOutcome {
    match result {
        Ok(()) => AttemptOutcome { status: "Sent", next_attempt_at: None, last_error: None },
        Err(e) if e.retryable && attempts < MAX_ATTEMPTS => {
            let backoff = 60i64.saturating_mul(1i64 << (attempts - 1).clamp(0, 6)).min(3600);
            let wait = e.retry_after_secs.map(|s| s as i64).unwrap_or(backoff).max(1);
            AttemptOutcome { status: "Queued", next_attempt_at: Some(now + wait), last_error: Some(e.message.clone()) }
        }
        Err(e) => AttemptOutcome {
            status: "Failed",
            next_attempt_at: None,
            last_error: Some(if e.retryable {
                format!("Gave up after {} tries. {}", attempts, e.message)
            } else {
                e.message.clone()
            }),
        },
    }
}

fn parse_list(json: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(json).unwrap_or_default()
}

/// At start-up: emails left "Sending" by a closed MMS are held for the Administrator.
pub fn hold_interrupted_sends() {
    if let Ok(conn) = crate::get_connection() {
        let n = conn
            .execute(
                "UPDATE email_outbox SET status = 'Check needed',
                     last_error = 'MMS closed while this email was being sent. Check message trace (tenant 2) or the test inbox before using Retry.'
                 WHERE status = 'Sending'",
                [],
            )
            .unwrap_or(0);
        if n > 0 {
            elog("WARN", format!("EMAIL interrupted sends held as Check needed: {}", n));
        }
    }
}

/// Claim the oldest due Queued email (marks it Sending). The database is released on return.
fn claim_next() -> Option<(i64, i64, OutgoingEmail)> {
    let conn = crate::get_connection().ok()?;
    if read_setting(&conn, "outbox_paused").as_deref() == Some("1") {
        return None;
    }
    let now = now_secs();
    let row = conn
        .query_row(
            "SELECT id, attempts, to_addresses, cc_addresses, bcc_addresses, subject, body FROM email_outbox
             WHERE status = 'Queued' AND (next_attempt_at IS NULL OR CAST(next_attempt_at AS INTEGER) <= ?1)
             ORDER BY id LIMIT 1",
            [now],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?)),
        )
        .ok()?;
    let (id, attempts, to, cc, bcc, subject, body) = row;
    let changed = conn
        .execute("UPDATE email_outbox SET status = 'Sending', attempts = attempts + 1 WHERE id = ?1 AND status = 'Queued'", [id])
        .ok()?;
    if changed != 1 {
        return None;
    }
    Some((id, attempts + 1, OutgoingEmail { to: parse_list(&to), cc: parse_list(&cc), bcc: parse_list(&bcc), subject, body }))
}

fn record_outcome(id: i64, o: &AttemptOutcome) {
    if let Ok(conn) = crate::get_connection() {
        let sent_at = if o.status == "Sent" { Some(now_secs().to_string()) } else { None };
        let _ = conn.execute(
            "UPDATE email_outbox SET status = ?2, next_attempt_at = ?3, last_error = ?4, sent_at = COALESCE(?5, sent_at) WHERE id = ?1",
            rusqlite::params![id, o.status, o.next_attempt_at.map(|n| n.to_string()), o.last_error, sent_at],
        );
    }
}

/// Send at most one email. Returns true if one was attempted (so the worker can go again at once).
pub async fn process_one() -> bool {
    let Some((id, attempts, email)) = claim_next() else { return false };
    elog("INFO", format!("EMAIL send attempt #{} try={}", id, attempts));
    let started = std::time::Instant::now();
    let result = send_email(&email).await;
    let ms = started.elapsed().as_millis() as i64;
    let now = now_secs();
    let outcome = outcome_after_attempt(attempts, &result, now);
    record_outcome(id, &outcome);
    log_attempt_outcome(id, attempts, &result, &outcome, ms, now);
    true
}

/// Started once from setup(). Runs on its own thread for the life of the app.
pub fn start_outbox_worker() {
    hold_interrupted_sends();
    std::thread::spawn(|| loop {
        // Work through everything that is due, then rest.
        while tauri::async_runtime::block_on(process_one()) {}
        std::thread::sleep(std::time::Duration::from_secs(WORKER_INTERVAL_SECS));
    });
}

// ---------------------------------------------------------------------------------------
// Queuing (steps 29 and 30): the one way an email enters the outbox.
//
// Workflow commands call queue_workflow_email() with the connection they already hold, as
// the last write of the action (step 33). Recipients are checked first (step 30): at most
// MAX_RECIPIENTS, and only allowed domains (others are refused and noted). Then Mail mode is
// applied. A repeat of the same dedupe key is ignored, so an action saved twice queues once.
// ---------------------------------------------------------------------------------------

pub const MAX_RECIPIENTS: usize = 20;

/// Plain-language problems with a typed list of addresses, or Ok with the cleaned list.
/// Used where a person types addresses (Test email screen, future manual buttons):
/// any address outside the allowed domains stops the whole send.
pub fn check_typed_recipients(to: &[String], cc: &[String], bcc: &[String]) -> Result<(Vec<String>, Vec<String>, Vec<String>), String> {
    let (to, cc, bcc) = (norm_list(to), norm_list(cc), norm_list(bcc));
    let all: Vec<&String> = to.iter().chain(cc.iter()).chain(bcc.iter()).collect();
    if to.is_empty() {
        return Err("Add at least one address in To.".to_string());
    }
    if all.len() > MAX_RECIPIENTS {
        return Err(format!("At most {} addresses per email (To, Cc and Bcc together).", MAX_RECIPIENTS));
    }
    let bad: Vec<String> = all.iter().filter(|a| !is_allowed_recipient(a)).map(|a| a.to_string()).collect();
    if !bad.is_empty() {
        return Err(format!(
            "Not allowed: {}. MMS only sends to {}.",
            bad.join(", "),
            ALLOWED_DOMAINS.join(", ")
        ));
    }
    Ok((to, cc, bcc))
}

pub struct WorkflowEmail<'a> {
    pub event: &'a str,
    pub record_type: &'a str,
    pub record_id: &'a str,
    /// Tells legitimate repeats apart (reminder number, new status); "" if none.
    pub step: &'a str,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
    /// The MMS user whose action caused the email (Redirect sends to them).
    pub triggered_by_user_id: Option<i64>,
}

fn user_email(conn: &rusqlite::Connection, user_id: i64) -> Option<String> {
    conn.query_row("SELECT email FROM app_users WHERE id = ?1", [user_id], |r| r.get::<_, String>(0)).ok()
}

/// Insert one outbox row. Returns false if the same dedupe key was already queued.
fn insert_row(
    conn: &rusqlite::Connection,
    key: &str,
    event: &str,
    record_type: &str,
    record_id: &str,
    d: &ModeDecision,
    mode: &str,
    is_test: bool,
    user_id: Option<i64>,
) -> Result<bool, String> {
    let j = |v: &Vec<String>| serde_json::to_string(v).unwrap_or_else(|_| "[]".to_string());
    let last_error = d.note.clone();
    let n = conn
        .execute(
            "INSERT OR IGNORE INTO email_outbox
               (dedupe_key, event, record_type, record_id, to_addresses, cc_addresses, bcc_addresses,
                would_have_gone_to, subject, body, status, mail_mode, is_test, attempts, last_error,
                created_by_user_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, ?14, ?15, ?16)",
            rusqlite::params![
                key, event, record_type, record_id, j(&d.to), j(&d.cc), j(&d.bcc),
                d.would_have_gone_to, d.subject, d.body, d.status, mode, is_test as i64, last_error,
                user_id, now_secs().to_string()
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(n == 1)
}

/// Queue an automatic email from a workflow action. Never fails the action because of an
/// address problem: bad addresses are refused and noted, and the row may be held as
/// "Check needed". It only returns Err if the database write itself fails.
pub fn queue_workflow_email(conn: &rusqlite::Connection, e: WorkflowEmail) -> Result<bool, String> {
    let key = dedupe_key(e.event, e.record_type, e.record_id, e.step);
    let mode = current_mail_mode(conn);
    let pilot = current_pilot_list(conn);
    let tester = e.triggered_by_user_id.and_then(|id| user_email(conn, id));
    let (mut to, mut cc) = (norm_list(&e.to), norm_list(&e.cc));
    let mut d = if to.len() + cc.len() > MAX_RECIPIENTS {
        to.truncate(MAX_RECIPIENTS);
        let room = MAX_RECIPIENTS.saturating_sub(to.len());
        cc.truncate(room);
        let mut d = apply_mail_mode(&mode, &to, &cc, &[], &e.subject, &e.body, tester.as_deref(), &pilot);
        d.note = Some(format!("More than {} recipients; only the first {} were kept. {}", MAX_RECIPIENTS, MAX_RECIPIENTS, d.note.unwrap_or_default()).trim().to_string());
        d
    } else {
        apply_mail_mode(&mode, &to, &cc, &[], &e.subject, &e.body, tester.as_deref(), &pilot)
    };
    if d.to.is_empty() && d.cc.is_empty() && d.status == "Queued" {
        d.status = "Check needed".to_string();
    }
    let inserted = insert_row(conn, &key, e.event, e.record_type, e.record_id, &d, &mode, false, e.triggered_by_user_id)?;
    if inserted {
        let refused = to.iter().chain(cc.iter()).filter(|a| !is_allowed_recipient(a)).count();
        log_queued(conn.last_insert_rowid(), e.event, &d, &mode, refused, false);
    }
    Ok(inserted)
}

// ---------------------------------------------------------------------------------------
// Send test email (step 32): Administration -> Email sender. Sends one email straight away
// (not through the outbox) to the signed-in Administrator, to prove sign-in and sending work.
// ---------------------------------------------------------------------------------------

#[tauri::command]
pub async fn send_test_connection_email(user_id: i64) -> Result<String, String> {
    let to = {
        let conn = crate::get_connection()?;
        require_admin(&conn, user_id)?;
        user_email(&conn, user_id).unwrap_or_default().trim().to_lowercase()
    }; // database released before the network call
    if !is_allowed_recipient(&to) {
        elog("INFO", format!("EMAIL connection test failed (user {}): the user's email is not on an allowed domain", user_id));
        return Err(format!(
            "Your MMS user email ({}) is not on an allowed domain, so the test email cannot be sent to it. Update it in People -> Users.",
            if to.is_empty() { "empty" } else { to.as_str() }
        ));
    }
    let email = OutgoingEmail {
        to: vec![to.clone()],
        cc: vec![],
        bcc: vec![],
        subject: mark_test("MMS test email", "").0,
        body: mark_test("", "This is a test email from MMS (Administration -> Email sender -> Send test email).\n\nIf you received it, MMS can sign in to tenant 2 and send as the configured sender.").1,
    };
    match send_email(&email).await {
        Ok(()) => {
            elog("INFO", format!("EMAIL connection test sent to={} (user {})", domains(&email.to), user_id));
            Ok(format!("Test email sent to {}. Check that inbox (and Junk) for a message from the sender address.", to))
        }
        Err(e) => {
            elog("INFO", format!("EMAIL connection test failed (user {}): {}", user_id, safe_reason(&e.message)));
            Err(format!("Test email not sent. {}", e.message))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Workflow emails (step 33). Each notify_* is called as the LAST step of an MMS action,
// after the action's own saves succeeded. It never fails the action: if queuing fails the
// problem is written to the MMS log and the action still returns success.
// Batch 1: report submitted (8.1), endorsed with Moderate/Critical faults (8.2), closed (8.7).
// ---------------------------------------------------------------------------------------

struct ReportInfo {
    asset_code: String,
    country: String,
    stage: String,
    submitted_by: String,
    /// Times of the latest submit and endorse/close, used so a report that legitimately
    /// goes through the same step again later still gets its email (but a double click does not).
    submitted_date: String,
    approved_date: String,
}

fn report_info(conn: &rusqlite::Connection, report_id: i64) -> Option<ReportInfo> {
    conn.query_row(
        "SELECT COALESCE(a.asset_code, ''), COALESCE(a.country, ''), COALESCE(r.submitted_by, ''),
                COALESCE(r.submitted_date, ''), COALESCE(r.approved_date, '')
         FROM mri_reports r LEFT JOIN assets a ON a.id = r.asset_id WHERE r.id = ?1",
        [report_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)),
    )
    .ok()
    .map(|(asset_code, country, submitted_by, submitted_date, approved_date)| ReportInfo {
        asset_code,
        country,
        stage: crate::get_compliance_stage(conn, report_id).unwrap_or_default(),
        submitted_by,
        submitted_date,
        approved_date,
    })
}

/// MMS keeps some people by name only (submitted_by, approved_by). Look up the active user
/// with exactly that name; None if there is none or more than one.
fn user_id_by_name(conn: &rusqlite::Connection, name: &str) -> Option<i64> {
    let mut stmt = conn
        .prepare("SELECT id FROM app_users WHERE TRIM(name) = TRIM(?1) AND COALESCE(active, 1) = 1")
        .ok()?;
    let ids: Vec<i64> = stmt.query_map([name], |r| r.get(0)).ok()?.filter_map(|r| r.ok()).collect();
    if ids.len() == 1 { Some(ids[0]) } else { None }
}

/// Active users of one role who cover a country: a matching country row, or no rows at all
/// (no rows = all countries, the same rule as the rest of MMS).
fn role_emails_for_country(conn: &rusqlite::Connection, role: &str, country: &str) -> Vec<String> {
    let mut stmt = match conn.prepare(
        "SELECT u.email FROM app_users u
         WHERE u.role = ?1 AND COALESCE(u.active, 1) = 1 AND COALESCE(TRIM(u.email), '') <> ''
           AND (EXISTS (SELECT 1 FROM user_country_access c WHERE c.user_id = u.id AND UPPER(TRIM(c.country)) = UPPER(TRIM(?2)))
                OR NOT EXISTS (SELECT 1 FROM user_country_access c WHERE c.user_id = u.id))
         ORDER BY u.name",
    ) {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    stmt.query_map(rusqlite::params![role, country], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
}

fn log_queue_problem(event: &str, record_id: i64, err: &str) {
    elog("WARN", format!("EMAIL queue failed: event={} record={} error={}", event, record_id, safe_reason(err)));
}

// ---------------------------------------------------------------------------------------
// Email steps in the app log (step 37, B14). One short line per step, in the Rust log format
// so a support bundle and the Support viewer show it. Recipient DOMAINS with counts only:
// never a full address, subject, body, secret or token. Logging never fails an action.
// ---------------------------------------------------------------------------------------

fn elog(level: &str, msg: String) {
    crate::diag::log_rust(level, &msg);
}

/// "sprint-ae.com x2, sprint-iq.com x1" (first-seen order), or "-" for an empty list.
pub fn domains(list: &[String]) -> String {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for a in list {
        let d = a.trim().rsplit_once('@').map(|(_, d)| d.to_lowercase()).unwrap_or_else(|| "?".to_string());
        match seen.iter_mut().find(|(x, _)| *x == d) {
            Some((_, n)) => *n += 1,
            None => seen.push((d, 1)),
        }
    }
    if seen.is_empty() {
        return "-".to_string();
    }
    seen.iter().map(|(d, n)| format!("{} x{}", d, n)).collect::<Vec<_>>().join(", ")
}

/// A reason that is safe to log: addresses cut to their domain, at most 200 characters.
fn safe_reason(s: &str) -> String {
    crate::diag::mask_addresses(s).chars().take(200).collect()
}

fn log_queued(id: i64, event: &str, d: &ModeDecision, mode: &str, refused: usize, is_test: bool) {
    elog("INFO", format!(
        "EMAIL queued #{} event={} status={} mode={} to={} cc={} bcc={} refused={} test={}",
        id, event, d.status, mode, domains(&d.to), domains(&d.cc), domains(&d.bcc), refused, if is_test { "yes" } else { "no" }
    ));
}

/// Log line for the end of one send attempt (called by process_one; public so the tests can
/// check it without sending anything).
pub fn log_attempt_outcome(id: i64, attempt: i64, result: &Result<(), SendError>, o: &AttemptOutcome, ms: i64, now: i64) {
    match result {
        Ok(()) => elog("INFO", format!("EMAIL sent #{} try={} ms={}", id, attempt, ms)),
        Err(e) => {
            let next = match o.next_attempt_at {
                Some(t) => format!("{} (in {} s)", crate::diag::utc_text(t), t - now),
                None => "none".to_string(),
            };
            elog("WARN", format!(
                "EMAIL send failed #{} try={} retryable={} next={} status={} reason={}",
                id, attempt, if e.retryable { "yes" } else { "no" }, next, o.status, safe_reason(&e.message)
            ));
        }
    }
}

fn queue_or_log(conn: &rusqlite::Connection, e: WorkflowEmail) {
    let (event, id) = (e.event.to_string(), e.record_id.to_string());
    if let Err(err) = queue_workflow_email(conn, e) {
        log_queue_problem(&event, id.parse().unwrap_or(0), &err);
    }
}

fn report_line(report_id: i64, info: &ReportInfo) -> String {
    let mut parts = vec![format!("MR-I report #{}", report_id)];
    if !info.asset_code.is_empty() { parts.push(format!("unit {}", info.asset_code)); }
    if !info.country.is_empty() { parts.push(info.country.clone()); }
    if !info.stage.is_empty() { parts.push(info.stage.clone()); }
    parts.join(" - ")
}

const FOOTER: &str = "\n\nOpen MMS to see the report. This email was sent automatically by MMS; please do not reply.";

/// One workflow email before Mail mode is applied: real recipients, subject and body.
pub struct Composed {
    pub event: &'static str,
    pub step: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
}

/// Events the Test email screen can simulate (the ones already coded).
pub const SIMULATED_EVENTS: [(&str, &str); 10] = [
    ("report-submitted", "MR-I report submitted (8.1)"),
    ("report-escalated", "Report escalated for fault review (8.2)"),
    ("fault-decision", "Fault decision made (8.3)"),
    ("fault-reminder", "Fault reminder (8.4)"),
    ("repair-assigned", "Repair assigned (8.5)"),
    ("repair-verified", "Repair verified (8.6)"),
    ("report-closed", "MR-I report closed (8.7)"),
    ("report-edited", "Submitted report edited (8.8)"),
    ("moc-exemption", "MOC exemption on the report's unit (8.9)"),
    ("template-step", "Template step for the report's template (8.10)"),
];

/// Build the email for a report event. `actor` is the name of whoever did the action.
/// For report-escalated, the reviewer and fault count are read from the report's faults.
pub fn compose_report_email(conn: &rusqlite::Connection, event: &str, report_id: i64, actor: &str) -> Option<Composed> {
    let info = report_info(conn, report_id)?;
    let line = report_line(report_id, &info);
    match event {
        "report-submitted" => Some(Composed {
            event: "report-submitted",
            step: info.submitted_date.clone(),
            to: role_emails_for_country(conn, "Job Supervisor", &info.country),
            cc: vec![],
            subject: format!("MR-I report #{} submitted - please endorse ({})", report_id, if info.asset_code.is_empty() { "unit" } else { info.asset_code.as_str() }),
            body: format!("{}\n\nSubmitted by {}. It is waiting for your endorsement.{}", line, actor, FOOTER),
        }),
        "report-escalated" => {
            let (reviewer, faults): (Option<i64>, i64) = conn
                .query_row(
                    "SELECT MAX(assigned_to_user_id), COUNT(*) FROM mri_fault_approvals WHERE report_id = ?1",
                    [report_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((None, 0));
            let n = faults.max(1);
            Some(Composed {
                event: "report-escalated",
                step: info.approved_date.clone(),
                to: reviewer.and_then(|id| user_email(conn, id)).into_iter().collect(),
                cc: vec![],
                subject: format!("Fault review needed: MR-I report #{} ({} fault{})", report_id, n, if n == 1 { "" } else { "s" }),
                body: format!("{}\n\nEndorsed by {} and escalated to you: {} Moderate/Critical fault{} need your decision in Pending Approvals.{}",
                    line, actor, n, if n == 1 { "" } else { "s" }, FOOTER),
            })
        }
        "report-closed" => Some(Composed {
            event: "report-closed",
            step: info.approved_date.clone(),
            to: user_id_by_name(conn, &info.submitted_by).and_then(|id| user_email(conn, id)).into_iter().collect(),
            cc: vec![],
            subject: format!("MR-I report #{} closed", report_id),
            body: format!("{}\n\nYour report was closed by {}.{}", line, actor, FOOTER),
        }),
        _ => None,
    }
}

fn queue_composed(conn: &rusqlite::Connection, report_id: i64, c: Composed, actor: &str) {
    let rid = report_id.to_string();
    queue_or_log(conn, WorkflowEmail {
        event: c.event,
        record_type: "mri_report",
        record_id: &rid,
        step: &c.step,
        to: c.to,
        cc: c.cc,
        subject: c.subject,
        body: c.body,
        triggered_by_user_id: user_id_by_name(conn, actor),
    });
}

/// 8.1: a report was submitted. Email the Job Supervisor(s) for the unit's country.
pub fn notify_report_submitted(conn: &rusqlite::Connection, report_id: i64, submitted_by: &str) {
    if let Some(c) = compose_report_email(conn, "report-submitted", report_id, submitted_by) {
        queue_composed(conn, report_id, c, submitted_by);
    }
}

/// 8.2: endorsed with Moderate/Critical faults. Email the assigned reviewer.
pub fn notify_report_escalated(conn: &rusqlite::Connection, report_id: i64, endorsed_by: &str, assigned_to_user_id: i64, fault_count: usize) {
    if let Some(mut c) = compose_report_email(conn, "report-escalated", report_id, endorsed_by) {
        // Use the values from this endorsement, in case older fault rows exist on the report.
        c.to = user_email(conn, assigned_to_user_id).into_iter().collect();
        let n = fault_count.max(1);
        let s = if n == 1 { "" } else { "s" };
        c.subject = format!("Fault review needed: MR-I report #{} ({} fault{})", report_id, n, s);
        if let Some(info) = report_info(conn, report_id) {
            c.body = format!("{}\n\nEndorsed by {} and escalated to you: {} Moderate/Critical fault{} need your decision in Pending Approvals.{}",
                report_line(report_id, &info), endorsed_by, n, s, FOOTER);
        }
        queue_composed(conn, report_id, c, endorsed_by);
    }
}

/// 8.7: the report was closed. Email the operator who submitted it.
pub fn notify_report_closed(conn: &rusqlite::Connection, report_id: i64, closed_by: &str) {
    if let Some(c) = compose_report_email(conn, "report-closed", report_id, closed_by) {
        queue_composed(conn, report_id, c, closed_by);
    }
}

// ---------------------------------------------------------------------------------------
// Batch 2 (step 33): fault decision (8.3), repair assigned (8.5), repair verified (8.6).
// ---------------------------------------------------------------------------------------

struct FaultInfo {
    report_id: i64,
    item: String,
    original_severity: String,
    decision: String,
    new_severity: Option<String>,
    reviewer: String,
    ack_user_id: Option<i64>,
    updated_date: String,
}

fn fault_info(conn: &rusqlite::Connection, approval_id: i64) -> Option<FaultInfo> {
    conn.query_row(
        "SELECT fa.report_id, COALESCE(cd.description, 'Checklist item'), fa.original_severity, fa.decision,
                fa.new_severity, COALESCE(fa.reviewer, ''), fa.acknowledgment_assigned_to_user_id, fa.updated_date
         FROM mri_fault_approvals fa
         LEFT JOIN template_checklist_items tci ON tci.id = fa.template_checklist_item_id
         LEFT JOIN checklist_databank cd ON cd.id = tci.checklist_item_id
         WHERE fa.id = ?1",
        [approval_id],
        |r| Ok(FaultInfo {
            report_id: r.get(0)?,
            item: r.get(1)?,
            original_severity: r.get(2)?,
            decision: r.get(3)?,
            new_severity: r.get(4)?,
            reviewer: r.get(5)?,
            ack_user_id: r.get(6)?,
            updated_date: r.get(7)?,
        }),
    )
    .ok()
}

/// (approval id, assignee user id, assigned_at, verified_by, verified_date, action_taken)
fn rectification_info(conn: &rusqlite::Connection, rect_id: i64) -> Option<(i64, Option<i64>, String, String, String, String)> {
    conn.query_row(
        "SELECT fault_approval_id, assigned_technician_user_id, COALESCE(assigned_at, ''),
                COALESCE(verified_by, ''), COALESCE(verified_date, ''), COALESCE(action_taken, '')
         FROM mri_fault_rectifications WHERE id = ?1",
        [rect_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )
    .ok()
}

fn operator_email(conn: &rusqlite::Connection, info: &ReportInfo) -> Vec<String> {
    user_id_by_name(conn, &info.submitted_by).and_then(|id| user_email(conn, id)).into_iter().collect()
}

fn unit_tag(conn: &rusqlite::Connection, report_id: i64) -> String {
    conn.query_row(
        "SELECT COALESCE(a.tag_status, '') FROM mri_reports r JOIN assets a ON a.id = r.asset_id WHERE r.id = ?1",
        [report_id],
        |r| r.get::<_, String>(0),
    )
    .unwrap_or_default()
}

/// 8.3: email for a saved (terminal) fault decision.
pub fn compose_fault_decision(conn: &rusqlite::Connection, approval_id: i64, actor: &str) -> Option<Composed> {
    let f = fault_info(conn, approval_id)?;
    let info = report_info(conn, f.report_id)?;
    let line = report_line(f.report_id, &info);
    let sev = match (&f.decision[..], &f.new_severity) {
        ("Reclassified", Some(n)) => format!("reclassified from {} to {}", f.original_severity, n),
        _ => format!("{} ({})", f.decision.to_lowercase(), f.original_severity),
    };
    let cc: Vec<String> = f.ack_user_id.and_then(|id| user_email(conn, id)).into_iter().collect();
    Some(Composed {
        event: "fault-decision",
        step: f.updated_date.clone(),
        to: operator_email(conn, &info),
        cc: cc.clone(),
        subject: format!("Fault decision on MR-I report #{}: {}", f.report_id, f.decision),
        body: format!(
            "{}\n\nFault: {}\nDecision: {}, by {}.{}{}",
            line, f.item, sev, if f.reviewer.is_empty() { actor } else { f.reviewer.as_str() },
            if cc.is_empty() { "" } else { "\nYou are copied because you are asked to acknowledge this decision in MMS." },
            FOOTER
        ),
    })
}

/// 8.5: email to the person a repair was assigned to.
pub fn compose_repair_assigned(conn: &rusqlite::Connection, rect_id: i64, actor: &str) -> Option<Composed> {
    let (approval_id, assignee, assigned_at, _, _, _) = rectification_info(conn, rect_id)?;
    let f = fault_info(conn, approval_id)?;
    let info = report_info(conn, f.report_id)?;
    let line = report_line(f.report_id, &info);
    Some(Composed {
        event: "repair-assigned",
        // Assignment time plus the person, so a change of assignee within the same second
        // is never taken for a repeat (checklist 33.5).
        step: format!("{}:{}", assigned_at, assignee.map(|id| id.to_string()).unwrap_or_default()),
        to: assignee.and_then(|id| user_email(conn, id)).into_iter().collect(),
        cc: vec![],
        subject: format!("Repair assigned to you: MR-I report #{} ({})", f.report_id, if info.asset_code.is_empty() { "unit" } else { info.asset_code.as_str() }),
        body: format!("{}\n\nFault: {} ({})\nAssigned to you by {}. Open the Rectification Queue in MMS for the details.{}",
            line, f.item, f.new_severity.as_deref().unwrap_or(&f.original_severity), actor, FOOTER),
    })
}

/// 8.6: email when a repair is verified.
pub fn compose_repair_verified(conn: &rusqlite::Connection, rect_id: i64, actor: &str) -> Option<Composed> {
    let (approval_id, _, _, verified_by, verified_date, action) = rectification_info(conn, rect_id)?;
    let f = fault_info(conn, approval_id)?;
    let info = report_info(conn, f.report_id)?;
    let line = report_line(f.report_id, &info);
    let tag = unit_tag(conn, f.report_id);
    let mut to = operator_email(conn, &info);
    for e in role_emails_for_country(conn, "Job Supervisor", &info.country) {
        if !to.contains(&e) { to.push(e); }
    }
    let tag_line = match tag.as_str() {
        "Green" => "The unit is back to Green.".to_string(),
        "" => String::new(),
        t => format!("The unit is still {}: other faults remain open.", t),
    };
    Some(Composed {
        event: "repair-verified",
        step: verified_date,
        to,
        cc: vec![],
        subject: format!("Repair verified: MR-I report #{} ({})", f.report_id, if info.asset_code.is_empty() { "unit" } else { info.asset_code.as_str() }),
        body: format!("{}\n\nFault: {}\nRepair verified by {}.{}\nAction taken: {}\n{}{}",
            line, f.item, if verified_by.is_empty() { actor } else { verified_by.as_str() },
            "", if action.is_empty() { "-" } else { action.as_str() }, tag_line, FOOTER),
    })
}

fn queue_fault_email(conn: &rusqlite::Connection, record_type: &str, record_id: i64, c: Composed, actor: &str) {
    let rid = record_id.to_string();
    queue_or_log(conn, WorkflowEmail {
        event: c.event,
        record_type,
        record_id: &rid,
        step: &c.step,
        to: c.to,
        cc: c.cc,
        subject: c.subject,
        body: c.body,
        triggered_by_user_id: user_id_by_name(conn, actor),
    });
}

/// 8.3: call after a terminal fault decision is saved.
pub fn notify_fault_decision(conn: &rusqlite::Connection, approval_id: i64, actor: &str) {
    if let Some(c) = compose_fault_decision(conn, approval_id, actor) {
        queue_fault_email(conn, "mri_fault", approval_id, c, actor);
    }
}

/// 8.5: call after a repair is assigned (only when the assignee changed).
pub fn notify_repair_assigned(conn: &rusqlite::Connection, rect_id: i64, actor: &str) {
    if let Some(c) = compose_repair_assigned(conn, rect_id, actor) {
        queue_fault_email(conn, "mri_rectification", rect_id, c, actor);
    }
}

/// 8.6: call after a repair is verified.
pub fn notify_repair_verified(conn: &rusqlite::Connection, rect_id: i64, actor: &str) {
    if let Some(c) = compose_repair_verified(conn, rect_id, actor) {
        queue_fault_email(conn, "mri_rectification", rect_id, c, actor);
    }
}

// ---------------------------------------------------------------------------------------
// Batch 3 (step 33): fault reminder (8.4), report edited after submission (8.8),
// MOC exemption created or revoked (8.9), MR-I template workflow (8.10).
// ---------------------------------------------------------------------------------------

/// Active users (not the Administrator) who hold a permission, with an email address.
fn emails_with_permission(conn: &rusqlite::Connection, code: &str) -> Vec<String> {
    let mut stmt = match conn.prepare(
        "SELECT id, email FROM app_users WHERE COALESCE(active, 1) = 1 AND role <> 'Administrator'
           AND COALESCE(TRIM(email), '') <> '' ORDER BY name",
    ) {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    let users: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    drop(stmt);
    users.into_iter().filter(|(id, _)| crate::user_has_permission(conn, *id, code)).map(|(_, e)| e).collect()
}

/// 8.4: a manager reminded the reviewer about a pending fault.
pub fn compose_fault_reminder(conn: &rusqlite::Connection, reminder_id: i64) -> Option<Composed> {
    let (approval_id, sender_id, sender_name): (i64, Option<i64>, String) = conn
        .query_row(
            "SELECT fault_approval_id, sent_by_user_id, COALESCE(sent_by_name, '') FROM mri_fault_reminders WHERE id = ?1",
            [reminder_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    let reviewer: Option<i64> = conn
        .query_row("SELECT assigned_to_user_id FROM mri_fault_approvals WHERE id = ?1", [approval_id], |r| r.get(0))
        .ok()
        .flatten();
    let f = fault_info(conn, approval_id)?;
    let info = report_info(conn, f.report_id)?;
    Some(Composed {
        event: "fault-reminder",
        step: reminder_id.to_string(),
        to: reviewer.and_then(|id| user_email(conn, id)).into_iter().collect(),
        cc: sender_id.and_then(|id| user_email(conn, id)).into_iter().collect(),
        subject: format!("Reminder: fault review waiting on MR-I report #{}", f.report_id),
        body: format!("{}\n\nFault: {} ({})\n{} reminds you that this fault is still waiting for your decision in Pending Approvals.{}",
            report_line(f.report_id, &info), f.item, f.original_severity, sender_name, FOOTER),
    })
}

pub fn notify_fault_reminder(conn: &rusqlite::Connection, reminder_id: i64, sender_name: &str) {
    let rec: Option<i64> = conn
        .query_row("SELECT fault_approval_id FROM mri_fault_reminders WHERE id = ?1", [reminder_id], |r| r.get(0))
        .ok();
    if let (Some(approval_id), Some(c)) = (rec, compose_fault_reminder(conn, reminder_id)) {
        queue_fault_email(conn, "mri_fault", approval_id, c, sender_name);
    }
}

/// 8.8: someone other than the submitter changed a submitted report. One email per editor
/// per report per day, so a busy editing session does not send one email per field.
pub fn compose_report_edited(conn: &rusqlite::Connection, report_id: i64, editor: &str, day: i64) -> Option<Composed> {
    let info = report_info(conn, report_id)?;
    Some(Composed {
        event: "report-edited",
        step: format!("{}:{}", day, editor.trim().to_lowercase()),
        to: operator_email(conn, &info),
        cc: vec![],
        subject: format!("Your MR-I report #{} was changed after submission", report_id),
        body: format!("{}\n\n{} changed your report after you submitted it. Open the report in MMS to see each change (Changes made after submission).{}",
            report_line(report_id, &info), editor, FOOTER),
    })
}

pub fn notify_report_edited(conn: &rusqlite::Connection, report_id: i64, editor: &str) {
    let editor = editor.trim();
    if editor.is_empty() {
        return;
    }
    let submitter: String = conn
        .query_row("SELECT COALESCE(submitted_by, '') FROM mri_reports WHERE id = ?1", [report_id], |r| r.get(0))
        .unwrap_or_default();
    if submitter.trim().eq_ignore_ascii_case(editor) {
        return; // the operator changing their own report is not told about it
    }
    let day = now_secs() / 86_400;
    if let Some(c) = compose_report_edited(conn, report_id, editor, day) {
        let rid = report_id.to_string();
        queue_or_log(conn, WorkflowEmail {
            event: c.event, record_type: "mri_report", record_id: &rid, step: &c.step,
            to: c.to, cc: c.cc, subject: c.subject, body: c.body,
            triggered_by_user_id: user_id_by_name(conn, editor),
        });
    }
}

/// 8.9: an MOC exemption was created or revoked. Email the Maintenance Manager / FSM for
/// the unit's country.
pub fn compose_moc(conn: &rusqlite::Connection, exemption_id: i64) -> Option<Composed> {
    let (asset_code, country, moc_ref, status, from, until, by_create, by_revoke, reason): (String, String, String, String, String, String, String, String, String) = conn
        .query_row(
            "SELECT COALESCE(a.asset_code, ''), COALESCE(a.country, ''), e.moc_reference, e.status, e.valid_from, e.valid_until,
                    COALESCE(e.created_by, ''), COALESCE(e.revoked_by, ''), COALESCE(e.revoke_reason, '')
             FROM asset_moc_exemptions e LEFT JOIN assets a ON a.id = e.asset_id WHERE e.id = ?1",
            [exemption_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
        )
        .ok()?;
    let revoked = status == "Revoked";
    let unit = if asset_code.is_empty() { "unit".to_string() } else { asset_code.clone() };
    let body = if revoked {
        format!("Unit {} ({})\n\nMOC exemption {} was revoked by {}.\nReason: {}\nThe unit can no longer be deployed under this exemption.{}",
            unit, country, moc_ref, by_revoke, reason, FOOTER)
    } else {
        format!("Unit {} ({})\n\nMOC exemption {} was recorded by {}, valid {} to {}.\nOpen the unit in the Asset Registry for the limitations and required controls.{}",
            unit, country, moc_ref, by_create, from, until, FOOTER)
    };
    Some(Composed {
        event: "moc-exemption",
        step: if revoked { "revoked".to_string() } else { "created".to_string() },
        to: role_emails_for_country(conn, "Maintenance Manager / FSM", &country),
        cc: vec![],
        subject: format!("MOC exemption {} for {}: {}", moc_ref, unit, if revoked { "revoked" } else { "recorded" }),
        body,
    })
}

pub fn notify_moc(conn: &rusqlite::Connection, exemption_id: i64, actor: &str) {
    if let Some(c) = compose_moc(conn, exemption_id) {
        queue_fault_email(conn, "moc_exemption", exemption_id, c, actor);
    }
}

/// 8.10: a template step was logged. Submitted -> FSM (endorse); Endorsed -> RSDM (approve);
/// Rejected or Approved -> the person who sent it for review.
pub fn compose_template_step(conn: &rusqlite::Connection, log_id: i64) -> Option<Composed> {
    let (template_id, action, by_name, note): (i64, String, String, String) = conn
        .query_row(
            "SELECT template_id, action, COALESCE(by_name, ''), COALESCE(note, '') FROM mri_template_approval_log WHERE id = ?1",
            [log_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok()?;
    let name: String = conn
        .query_row("SELECT template_name FROM mri_templates WHERE id = ?1", [template_id], |r| r.get(0))
        .unwrap_or_else(|_| format!("Template #{}", template_id));
    let preparer: Vec<String> = conn
        .query_row(
            "SELECT by_user_id FROM mri_template_approval_log WHERE template_id = ?1 AND action = 'Submitted' AND id <= ?2 ORDER BY id DESC LIMIT 1",
            rusqlite::params![template_id, log_id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
        .and_then(|id| user_email(conn, id))
        .into_iter()
        .collect();
    let note_line = if note.trim().is_empty() { String::new() } else { format!("\nNote: {}", note.trim()) };
    let (to, subject, what) = match action.as_str() {
        "Submitted" => (emails_with_permission(conn, "mri_templates.endorse"),
            format!("MR-I template \"{}\" sent for your review", name),
            format!("{} sent it for review. Please endorse it or send it back (Administration -> MR-I templates).", by_name)),
        "Endorsed" => (emails_with_permission(conn, "mri_templates.approve"),
            format!("MR-I template \"{}\" endorsed - please approve", name),
            format!("{} endorsed it. Please approve it or send it back (Administration -> MR-I templates).", by_name)),
        "Rejected" => (preparer,
            format!("MR-I template \"{}\" sent back", name),
            format!("{} sent it back for changes.", by_name)),
        "Approved" => (preparer,
            format!("MR-I template \"{}\" approved and in use", name),
            format!("{} approved it. It is now the template in use for its kind of unit.", by_name)),
        _ => return None,
    };
    Some(Composed {
        event: "template-step",
        step: log_id.to_string(),
        to,
        cc: vec![],
        subject,
        body: format!("MR-I template: {}\n\n{}{}{}", name, what, note_line, FOOTER),
    })
}

/// Queue a template email built with compose_template_step (used for Approved).
pub fn queue_template_email(conn: &rusqlite::Connection, template_id: i64, c: Composed, actor: &str) {
    queue_fault_email(conn, "mri_template", template_id, c, actor);
}

/// Call after log_template_action for Submitted, Endorsed, Rejected or Approved.
pub fn notify_template_step(conn: &rusqlite::Connection, template_id: i64, actor: &str) {
    let log_id: Option<i64> = conn
        .query_row("SELECT MAX(id) FROM mri_template_approval_log WHERE template_id = ?1", [template_id], |r| r.get(0))
        .ok()
        .flatten();
    if let Some(c) = log_id.and_then(|id| compose_template_step(conn, id)) {
        queue_fault_email(conn, "mri_template", template_id, c, actor);
    }
}

/// For the Test email screen: build a fault/repair email from the latest matching record
/// on a report.
fn compose_from_report(conn: &rusqlite::Connection, event: &str, report_id: i64, actor: &str) -> Option<Composed> {
    let latest = |sql: &str| conn.query_row(sql, [report_id], |r| r.get::<_, i64>(0)).ok();
    match event {
        "fault-decision" => latest("SELECT id FROM mri_fault_approvals WHERE report_id = ?1 AND decision <> 'Pending' ORDER BY updated_date DESC, id DESC LIMIT 1")
            .and_then(|id| compose_fault_decision(conn, id, actor)),
        "repair-assigned" => latest("SELECT fr.id FROM mri_fault_rectifications fr JOIN mri_fault_approvals fa ON fa.id = fr.fault_approval_id
                                     WHERE fa.report_id = ?1 AND fr.assigned_technician_user_id IS NOT NULL ORDER BY fr.id DESC LIMIT 1")
            .and_then(|id| compose_repair_assigned(conn, id, actor)),
        "repair-verified" => latest("SELECT fr.id FROM mri_fault_rectifications fr JOIN mri_fault_approvals fa ON fa.id = fr.fault_approval_id
                                     WHERE fa.report_id = ?1 AND fr.verified_date IS NOT NULL ORDER BY fr.id DESC LIMIT 1")
            .and_then(|id| compose_repair_verified(conn, id, actor)),
        "fault-reminder" => latest("SELECT r.id FROM mri_fault_reminders r JOIN mri_fault_approvals fa ON fa.id = r.fault_approval_id
                                    WHERE fa.report_id = ?1 ORDER BY r.id DESC LIMIT 1")
            .and_then(|id| compose_fault_reminder(conn, id)),
        "report-edited" => compose_report_edited(conn, report_id, actor, now_secs() / 86_400),
        "moc-exemption" => latest("SELECT e.id FROM asset_moc_exemptions e JOIN mri_reports r ON r.asset_id = e.asset_id
                                   WHERE r.id = ?1 ORDER BY e.id DESC LIMIT 1")
            .and_then(|id| compose_moc(conn, id)),
        "template-step" => latest("SELECT l.id FROM mri_template_approval_log l JOIN mri_reports r ON r.template_id = l.template_id
                                   WHERE r.id = ?1 AND l.action IN ('Submitted', 'Endorsed', 'Rejected', 'Approved') ORDER BY l.id DESC LIMIT 1")
            .and_then(|id| compose_template_step(conn, id)),
        _ => compose_report_email(conn, event, report_id, actor),
    }
}

// ---------------------------------------------------------------------------------------
// Test email screen (step 35): Administration -> Email -> Outbox -> Send a test email.
// Addresses are typed by hand (To, Cc, Bcc) and checked against the allowed domains; one
// bad address stops the send. "Simulate" builds a real workflow email from an existing
// report but sends it ONLY to the typed addresses, listing who it would have gone to.
// It goes through the outbox (shown as a test email). In Dry run nothing is sent.
// ---------------------------------------------------------------------------------------

#[derive(serde::Serialize)]
pub struct SimEvent {
    pub code: String,
    pub label: String,
}

#[tauri::command]
pub fn get_test_email_events(user_id: i64) -> Result<Vec<SimEvent>, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    Ok(SIMULATED_EVENTS.iter().map(|(c, l)| SimEvent { code: c.to_string(), label: l.to_string() }).collect())
}

#[tauri::command]
pub fn send_admin_test_email(
    user_id: i64,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    event: Option<String>,
    report_id: Option<i64>,
) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let (to, cc, bcc) = check_typed_recipients(&to, &cc, &bcc)?;
    let admin_name: String = conn
        .query_row("SELECT name FROM app_users WHERE id = ?1", [user_id], |r| r.get(0))
        .unwrap_or_else(|_| "Administrator".to_string());
    let (event_code, record_id, subject, body, whgt) = match event.as_deref().filter(|e| !e.is_empty() && *e != "plain") {
        None => (
            "test-plain".to_string(),
            None,
            mark_test("MMS test email", "").0,
            mark_test("", &format!("This is a test email from MMS, sent by {} from Administration -> Email -> Outbox.", admin_name)).1,
            None,
        ),
        Some(ev) => {
            let rid = report_id.ok_or("Enter the number of an existing MR-I report to simulate.")?;
            let exists: i64 = conn
                .query_row("SELECT COUNT(*) FROM mri_reports WHERE id = ?1", [rid], |r| r.get(0))
                .unwrap_or(0);
            if exists == 0 {
                return Err(format!("There is no MR-I report #{} in this MMS.", rid));
            }
            let c = compose_from_report(&conn, ev, rid, &admin_name)
                .ok_or("That report has no record for this event yet (for example no fault decision, assigned repair or verified repair). Pick another report or event.")?;
            let real = describe(&norm_list(&c.to), &norm_list(&c.cc), &[]);
            (
                format!("test-{}", c.event),
                Some(rid.to_string()),
                mark_test(&c.subject, "").0,
                mark_test("", &format!("Would have gone to: {}\n(Simulated by {}; this test went only to the addresses typed on the Test email screen.)\n\n{}", real, admin_name, c.body)).1,
                Some(real),
            )
        }
    };
    let mode = current_mail_mode(&conn);
    let status = if mode == "Dry run" { "Dry run" } else { "Queued" };
    let d = ModeDecision {
        status: status.to_string(),
        to, cc, bcc,
        subject, body,
        would_have_gone_to: whgt,
        note: None,
    };
    let key = manual_key(&event_code, user_id);
    if insert_row(&conn, &key, &event_code, "mri_report", record_id.as_deref().unwrap_or(""), &d, &mode, true, Some(user_id))? {
        log_queued(conn.last_insert_rowid(), &event_code, &d, &mode, 0, true);
    }
    let paused = read_setting(&conn, "outbox_paused").as_deref() == Some("1");
    Ok(if status == "Dry run" {
        "Mail mode is Dry run, so nothing was sent. The test email is in the Outbox as Dry run.".to_string()
    } else if paused {
        "Test email queued. The outbox is paused, so it will be sent once you click Resume outbox.".to_string()
    } else {
        "Test email queued. It will be sent within a minute; watch its status below.".to_string()
    })
}

// ---------------------------------------------------------------------------------------
// Outbox screen (step 35): Administration -> Email -> Outbox, Administrator only.
// Lists emails with status and reason; Retry (Failed / Check needed), Cancel (anything not
// yet sent) and Pause outbox. Bodies are shown only to the Administrator; no secrets here.
// ---------------------------------------------------------------------------------------

#[derive(serde::Serialize)]
pub struct OutboxRow {
    pub id: i64,
    pub event: String,
    pub record_type: Option<String>,
    pub record_id: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub would_have_gone_to: Option<String>,
    pub subject: String,
    pub body: String,
    pub status: String,
    pub mail_mode: String,
    pub is_test: bool,
    pub attempts: i64,
    pub next_attempt_at: Option<String>,
    pub last_error: Option<String>,
    pub created_by: Option<String>,
    pub created_at: String,
    pub sent_at: Option<String>,
}

#[derive(serde::Serialize)]
pub struct OutboxView {
    pub rows: Vec<OutboxRow>,
    pub counts: Vec<(String, i64)>,
    pub paused: bool,
    pub mail_mode: String,
}

#[tauri::command]
pub fn get_outbox(user_id: i64, status: Option<String>, limit: Option<i64>) -> Result<OutboxView, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let limit = limit.unwrap_or(200).clamp(1, 1000);
    let status = status.filter(|s| !s.is_empty() && s != "All");
    let mut stmt = conn
        .prepare(
            "SELECT o.id, o.event, o.record_type, o.record_id, o.to_addresses, o.cc_addresses, o.bcc_addresses,
                    o.would_have_gone_to, o.subject, o.body, o.status, o.mail_mode, o.is_test, o.attempts,
                    o.next_attempt_at, o.last_error, u.name, o.created_at, o.sent_at
             FROM email_outbox o LEFT JOIN app_users u ON u.id = o.created_by_user_id
             WHERE (?1 IS NULL OR o.status = ?1)
             ORDER BY o.id DESC LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![status, limit], |r| {
            Ok(OutboxRow {
                id: r.get(0)?,
                event: r.get(1)?,
                record_type: r.get(2)?,
                record_id: r.get(3)?,
                to: parse_list(&r.get::<_, String>(4)?),
                cc: parse_list(&r.get::<_, String>(5)?),
                bcc: parse_list(&r.get::<_, String>(6)?),
                would_have_gone_to: r.get(7)?,
                subject: r.get(8)?,
                body: r.get(9)?,
                status: r.get(10)?,
                mail_mode: r.get(11)?,
                is_test: r.get::<_, i64>(12)? != 0,
                attempts: r.get(13)?,
                next_attempt_at: r.get(14)?,
                last_error: r.get(15)?,
                created_by: r.get(16)?,
                created_at: r.get(17)?,
                sent_at: r.get(18)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);
    let mut cstmt = conn
        .prepare("SELECT status, COUNT(*) FROM email_outbox GROUP BY status ORDER BY status")
        .map_err(|e| e.to_string())?;
    let counts = cstmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(cstmt);
    Ok(OutboxView {
        rows,
        counts,
        paused: read_setting(&conn, "outbox_paused").as_deref() == Some("1"),
        mail_mode: current_mail_mode(&conn),
    })
}

#[tauri::command]
pub fn retry_outbox_email(user_id: i64, id: i64) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let (status, to, cc, bcc): (String, String, String, String) = conn
        .query_row(
            "SELECT status, to_addresses, cc_addresses, bcc_addresses FROM email_outbox WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(|_| "That email is no longer in the outbox.".to_string())?;
    if status != "Failed" && status != "Check needed" {
        return Err(format!("Only Failed or Check needed emails can be retried (this one is {}).", status));
    }
    if parse_list(&to).is_empty() && parse_list(&cc).is_empty() && parse_list(&bcc).is_empty() {
        return Err("This email has no recipients MMS may send to, so Retry would fail again. Fix the user's email or the pilot list; Cancel this one.".to_string());
    }
    conn.execute(
        "UPDATE email_outbox SET status = 'Queued', attempts = 0, next_attempt_at = NULL,
             last_error = 'Retried by Administrator at ' || ?2 WHERE id = ?1",
        rusqlite::params![id, now_secs().to_string()],
    )
    .map_err(|e| e.to_string())?;
    elog("INFO", format!("EMAIL admin retry #{} -> Queued (user {})", id, user_id));
    Ok("Email queued again. It will be sent within a minute if MMS is online.".to_string())
}

#[tauri::command]
pub fn cancel_outbox_email(user_id: i64, id: i64) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    let n = conn
        .execute(
            "UPDATE email_outbox SET status = 'Cancelled', next_attempt_at = NULL,
                 last_error = 'Cancelled by Administrator at ' || ?2
             WHERE id = ?1 AND status IN ('Queued', 'Failed', 'Check needed', 'Not on pilot list', 'Dry run')",
            rusqlite::params![id, now_secs().to_string()],
        )
        .map_err(|e| e.to_string())?;
    if n == 1 {
        elog("INFO", format!("EMAIL admin cancel #{} -> Cancelled (user {})", id, user_id));
        Ok("Email cancelled. It will not be sent.".to_string())
    } else {
        Err("This email is being sent or was already sent or cancelled, so it cannot be cancelled.".to_string())
    }
}

#[tauri::command]
pub fn set_outbox_paused(user_id: i64, paused: bool) -> Result<String, String> {
    let conn = crate::get_connection()?;
    require_admin(&conn, user_id)?;
    write_setting(&conn, "outbox_paused", if paused { "1" } else { "0" }, user_id)?;
    elog("INFO", format!("EMAIL outbox {} (user {})", if paused { "paused" } else { "resumed" }, user_id));
    Ok(if paused {
        "Outbox paused. Nothing is sent until you resume; new emails still wait in the outbox.".to_string()
    } else {
        "Outbox resumed. Waiting emails will be sent within a minute.".to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_inputs_give_same_key() {
        assert_eq!(
            dedupe_key("report-submitted", "mri_report", "123", ""),
            dedupe_key("report-submitted", "mri_report", "123", "")
        );
        assert_eq!(
            dedupe_key("report-submitted", "mri_report", "123", ""),
            "report-submitted:mri_report:123"
        );
    }

    #[test]
    fn different_record_or_step_gives_different_key() {
        let a = dedupe_key("fault-reminder", "fault", "45", "1");
        assert_ne!(a, dedupe_key("fault-reminder", "fault", "46", "1"));
        assert_ne!(a, dedupe_key("fault-reminder", "fault", "45", "2"));
        assert_ne!(a, dedupe_key("fault-decision", "fault", "45", "1"));
    }

    #[test]
    fn case_and_spaces_do_not_create_duplicates() {
        assert_eq!(
            dedupe_key(" Report-Submitted ", "MRI_Report", " 123", ""),
            dedupe_key("report-submitted", "mri_report", "123", "")
        );
    }

    #[test]
    fn colons_in_values_cannot_collide() {
        assert_ne!(
            dedupe_key("a", "b:c", "d", ""),
            dedupe_key("a", "b", "c:d", "")
        );
    }

    #[test]
    fn manual_keys_are_unique_per_click() {
        let a = manual_key("test", 7);
        let b = manual_key("test", 7);
        assert_ne!(a, b);
        assert!(a.starts_with("manual:test:7:"));
    }

    #[test]
    fn guid_check() {
        assert!(is_guid("747f1eb7-c0f1-41ba-ba34-90f55deaaf88"));
        assert!(!is_guid("747f1eb7c0f141baba3490f55deaaf88"));
        assert!(!is_guid("747f1eb7-c0f1-41ba-ba34-90f55deaaf8z"));
        assert!(!is_guid(""));
    }

    #[test]
    fn sender_must_be_on_tenant2_domain() {
        assert!(is_valid_sender("mms@sprint-hq.com"));
        assert!(is_valid_sender(" MMS@Sprint-HQ.com "));
        assert!(!is_valid_sender("mms@sprint-ae.com"));
        assert!(!is_valid_sender("mms@sprint-hq.com.evil.com"));
        assert!(!is_valid_sender("@sprint-hq.com"));
        assert!(!is_valid_sender("mms sprint-hq.com"));
    }

    #[test]
    fn secret_shape_check() {
        assert!(looks_like_client_secret("abcD8Q~0123456789xyzABCDEFghijkLMNOP")); // shape only, not a real secret
        assert!(!looks_like_client_secret("short"));
        assert!(!looks_like_client_secret("has a space in it 1234567890"));
        assert!(!looks_like_client_secret("747f1eb7-c0f1-41ba-ba34-90f55deaaf88"));
    }

    #[test]
    fn payload_has_to_cc_bcc_and_plain_text() {
        let e = OutgoingEmail {
            to: vec!["a@sprint-ae.com".into()],
            cc: vec!["b@sprint-iq.com".into()],
            bcc: vec![],
            subject: "[TEST] Hello".into(),
            body: "Line 1".into(),
        };
        let p = send_mail_payload(&e);
        assert_eq!(p["message"]["toRecipients"][0]["emailAddress"]["address"], "a@sprint-ae.com");
        assert_eq!(p["message"]["ccRecipients"][0]["emailAddress"]["address"], "b@sprint-iq.com");
        assert!(p["message"].get("bccRecipients").is_none());
        assert_eq!(p["message"]["body"]["contentType"], "Text");
        assert_eq!(p["saveToSentItems"], true);
    }

    #[test]
    fn retry_rules() {
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(400));
        assert!(!is_retryable_status(403));
        assert_eq!(parse_retry_after(Some("12")), Some(12));
        assert_eq!(parse_retry_after(Some("99999")), Some(3600));
        assert_eq!(parse_retry_after(Some("soon")), None);
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn error_summary_is_short_and_safe() {
        let body = r#"{"error":"invalid_client","error_description":"AADSTS7000215: Invalid client secret provided.\r\nTrace ID: x"}"#;
        assert_eq!(summarize_error(body), "invalid_client: AADSTS7000215: Invalid client secret provided.");
        let graph = r#"{"error":{"code":"ErrorAccessDenied","message":"Access is denied."}}"#;
        assert_eq!(summarize_error(graph), "ErrorAccessDenied: Access is denied.");
        assert_eq!(summarize_error("not json"), "unknown");
    }

    fn v(a: &[&str]) -> Vec<String> { a.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn log_shows_domains_and_counts_only() {
        assert_eq!(domains(&v(&["a@sprint-ae.com", "B@Sprint-AE.com", "c@sprint-iq.com"])), "sprint-ae.com x2, sprint-iq.com x1");
        assert_eq!(domains(&[]), "-");
        assert_eq!(domains(&v(&["no-at-sign"])), "? x1");
        assert!(!safe_reason("Tenant 2 refused to send as mms@sprint-hq.com (403).").contains("mms@"));
        assert_eq!(safe_reason(&"x".repeat(500)).len(), 200);
    }

    #[test]
    fn allowed_domains_only() {
        assert!(is_allowed_recipient("jbritanico@sprint-ae.com"));
        assert!(is_allowed_recipient("QHSE@Sprint-IQ.com"));
        assert!(!is_allowed_recipient("jrxtasic@gmail.com"));
        assert!(!is_allowed_recipient("x@sprint-hq.com"));
        assert!(!is_allowed_recipient("x@sprint-ae.com.evil.com"));
        assert!(!is_allowed_recipient("a@b@sprint-ae.com"));
        assert!(!is_allowed_recipient("a, b@sprint-ae.com"));
    }

    #[test]
    fn redirect_goes_only_to_tester() {
        let d = apply_mail_mode("Redirect", &v(&["js@sprint-pk.com"]), &v(&["mgr@sprint-pk.com"]), &[], "Report submitted", "Body",
            Some("Tester@sprint-ae.com"), &[]);
        assert_eq!(d.status, "Queued");
        assert_eq!(d.to, v(&["tester@sprint-ae.com"]));
        assert!(d.cc.is_empty() && d.bcc.is_empty());
        assert_eq!(d.subject, "[TEST MESSAGE FROM MMS 2.0] Report submitted");
        assert!(d.body.starts_with(TEST_LINE));
        assert!(d.body.contains("Would have gone to: To: js@sprint-pk.com; Cc: mgr@sprint-pk.com"));
    }

    #[test]
    fn redirect_without_valid_tester_is_held() {
        let d = apply_mail_mode("Redirect", &v(&["js@sprint-pk.com"]), &[], &[], "S", "B", Some("me@gmail.com"), &[]);
        assert_eq!(d.status, "Check needed");
        assert!(d.to.is_empty());
        let d = apply_mail_mode("Redirect", &v(&["js@sprint-pk.com"]), &[], &[], "S", "B", None, &[]);
        assert_eq!(d.status, "Check needed");
    }

    #[test]
    fn unknown_mode_fails_safe_as_redirect() {
        let d = apply_mail_mode("Whatever", &v(&["js@sprint-pk.com"]), &[], &[], "S", "B", Some("t@sprint-ae.com"), &[]);
        assert_eq!(d.to, v(&["t@sprint-ae.com"]));
    }

    #[test]
    fn allow_list_keeps_only_pilot_users() {
        let d = apply_mail_mode("Allow-list", &v(&["a@sprint-ae.com", "b@sprint-ae.com"]), &[], &[], "S", "B", None, &v(&["A@sprint-ae.com"]));
        assert_eq!(d.status, "Queued");
        assert_eq!(d.to, v(&["a@sprint-ae.com"]));
        assert!(d.note.unwrap().contains("Not on pilot list: b@sprint-ae.com"));
        let d = apply_mail_mode("Allow-list", &v(&["b@sprint-ae.com"]), &[], &[], "S", "B", None, &v(&["a@sprint-ae.com"]));
        assert_eq!(d.status, "Not on pilot list");
    }

    #[test]
    fn live_refuses_outside_domains_and_dry_run_sends_nothing() {
        let d = apply_mail_mode("Live", &v(&["a@sprint-ae.com", "jrxtasic@gmail.com"]), &[], &[], "S", "B", None, &[]);
        assert_eq!(d.status, "Queued");
        assert_eq!(d.to, v(&["a@sprint-ae.com"]));
        assert!(d.note.unwrap().contains("jrxtasic@gmail.com"));
        let d = apply_mail_mode("Live", &v(&["jrxtasic@gmail.com"]), &[], &[], "S", "B", None, &[]);
        assert_eq!(d.status, "Check needed");
        let d = apply_mail_mode("Dry run", &v(&["a@sprint-ae.com"]), &[], &[], "S", "B", None, &[]);
        assert_eq!(d.status, "Dry run");
    }

    #[test]
    fn worker_outcomes() {
        let now = 1_000;
        assert_eq!(outcome_after_attempt(1, &Ok(()), now).status, "Sent");
        let busy = Err(SendError::retry("busy", None));
        let o = outcome_after_attempt(1, &busy, now);
        assert_eq!((o.status, o.next_attempt_at), ("Queued", Some(now + 60)));
        assert_eq!(outcome_after_attempt(3, &busy, now).next_attempt_at, Some(now + 240));
        assert_eq!(outcome_after_attempt(7, &busy, now).next_attempt_at, Some(now + 3600));
        let throttled = Err(SendError::retry("429", Some(17)));
        assert_eq!(outcome_after_attempt(2, &throttled, now).next_attempt_at, Some(now + 17));
        let o = outcome_after_attempt(MAX_ATTEMPTS, &busy, now);
        assert_eq!(o.status, "Failed");
        assert!(o.last_error.unwrap().starts_with("Gave up after 8 tries."));
        let refused = Err(SendError::fatal("403"));
        assert_eq!(outcome_after_attempt(1, &refused, now).status, "Failed");
    }

    #[test]
    fn typed_recipients_are_checked() {
        assert!(check_typed_recipients(&v(&["a@sprint-ae.com"]), &v(&["b@sprint-iq.com"]), &v(&["c@sprint-pk.com"])).is_ok());
        let e = check_typed_recipients(&v(&["a@sprint-ae.com", "jrxtasic@gmail.com"]), &[], &[]).unwrap_err();
        assert!(e.contains("Not allowed: jrxtasic@gmail.com"));
        assert!(check_typed_recipients(&[], &v(&["b@sprint-iq.com"]), &[]).is_err());
        let many: Vec<String> = (0..21).map(|i| format!("u{}@sprint-ae.com", i)).collect();
        assert!(check_typed_recipients(&many, &[], &[]).unwrap_err().contains("At most 20"));
    }

    fn test_db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE app_users (id INTEGER PRIMARY KEY, email TEXT, role TEXT);
             CREATE TABLE email_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL, updated_by_user_id INTEGER);
             CREATE TABLE email_outbox (id INTEGER PRIMARY KEY AUTOINCREMENT, dedupe_key TEXT NOT NULL UNIQUE, event TEXT NOT NULL,
               record_type TEXT, record_id TEXT, to_addresses TEXT NOT NULL DEFAULT '[]', cc_addresses TEXT NOT NULL DEFAULT '[]',
               bcc_addresses TEXT NOT NULL DEFAULT '[]', would_have_gone_to TEXT, subject TEXT NOT NULL, body TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'Queued', mail_mode TEXT NOT NULL DEFAULT 'Redirect', is_test INTEGER NOT NULL DEFAULT 0,
               attempts INTEGER NOT NULL DEFAULT 0, next_attempt_at TEXT, last_error TEXT, created_by_user_id INTEGER,
               created_at TEXT NOT NULL, sent_at TEXT);
             INSERT INTO app_users (id, email, role) VALUES (7, 'tester@sprint-ae.com', 'Operator');",
        ).unwrap();
        c
    }

    fn wf(to: &[&str]) -> WorkflowEmail<'static> {
        WorkflowEmail { event: "report-submitted", record_type: "mri_report", record_id: "123", step: "",
            to: v(to), cc: vec![], subject: "Report submitted".into(), body: "Body".into(), triggered_by_user_id: Some(7) }
    }

    #[test]
    fn same_event_twice_queues_once() {
        let c = test_db();
        assert!(queue_workflow_email(&c, wf(&["js@sprint-pk.com"])).unwrap());
        assert!(!queue_workflow_email(&c, wf(&["js@sprint-pk.com"])).unwrap());
        let n: i64 = c.query_row("SELECT COUNT(*) FROM email_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn default_mode_redirects_to_the_tester() {
        let c = test_db();
        queue_workflow_email(&c, wf(&["js@sprint-pk.com"])).unwrap();
        let (to, status, mode, subj): (String, String, String, String) = c.query_row(
            "SELECT to_addresses, status, mail_mode, subject FROM email_outbox", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!(to, "[\"tester@sprint-ae.com\"]");
        assert_eq!(status, "Queued");
        assert_eq!(mode, "Redirect");
        assert!(subj.starts_with(TEST_TAG));
    }

    #[test]
    fn live_with_only_outside_addresses_is_held() {
        let c = test_db();
        c.execute("INSERT INTO email_settings (key, value, updated_at) VALUES ('mail_mode', 'Live', '0')", []).unwrap();
        queue_workflow_email(&c, wf(&["jrxtasic@gmail.com"])).unwrap();
        let status: String = c.query_row("SELECT status FROM email_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(status, "Check needed");
    }

    #[test]
    fn test_marker_in_every_mode_except_live() {
        for mode in ["Dry run", "Redirect", "Allow-list"] {
            let d = apply_mail_mode(mode, &v(&["a@sprint-ae.com"]), &[], &[], "S", "B", Some("a@sprint-ae.com"), &v(&["a@sprint-ae.com"]));
            assert!(d.subject.starts_with(TEST_TAG), "{}", mode);
            assert!(d.body.starts_with(TEST_LINE), "{}", mode);
        }
        let d = apply_mail_mode("Live", &v(&["a@sprint-ae.com"]), &[], &[], "S", "B", None, &[]);
        assert_eq!(d.subject, "S");
        assert_eq!(d.body, "B");
        let (s1, b1) = mark_test("S", "B");
        assert_eq!(mark_test(&s1, &b1), (s1.clone(), b1.clone()));
    }
}
