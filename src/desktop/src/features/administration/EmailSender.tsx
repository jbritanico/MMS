import { useEffect, useState, type CSSProperties } from "react";
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { invoke } from "../../lib/ipc";
import { useCurrentUser } from "../../lib/currentUser";
import { useReportAdminHints } from "./AdminIsoGuide";

// Administration -> Email sender (Administrator only, step 25).
// Tenant 2 IDs and the sender address are stored in MMS. The client secret goes straight to
// Windows Credential Manager on this PC and is never shown again. Saving uses the raw Tauri
// call (not lib/ipc) so the secret is never written to the support command log.

interface MailModeSettings {
  mode: string;
  pilot_list: string[];
  changed_at: string | null;
  allowed_domains: string[];
}

const MODES: { value: string; text: string }[] = [
  { value: "Dry run", text: "Dry run: nothing is sent; the Outbox shows what would have been." },
  { value: "Redirect", text: "Redirect (beta testing): each email goes only to the tester who triggered it, marked TEST MESSAGE FROM MMS 2.0, listing who it would have gone to." },
  { value: "Allow-list", text: "Allow-list (pilot): real emails, but only to the addresses on the pilot list below, marked TEST MESSAGE FROM MMS 2.0." },
  { value: "Live", text: "Live (go-live): normal sending to the real recipients." },
];

interface EmailSenderSettings {
  tenant_id: string;
  client_id: string;
  sender: string;
  secret_saved: boolean;
  secret_saved_at: string | null;
  secret_note: string | null;
}

// MMS stores times as seconds since 1970; show them as a local date and time.
function when(v: string | null | undefined): string {
  if (!v) return "";
  const n = Number(v);
  return Number.isFinite(n) && n > 1e9 ? new Date(n * 1000).toLocaleString() : v;
}

function EmailSender() {
  const { user } = useCurrentUser();
  const userId = user?.id ?? 0;
  const [loaded, setLoaded] = useState<EmailSenderSettings | null>(null);
  const [tenantId, setTenantId] = useState("");
  const [clientId, setClientId] = useState("");
  const [sender, setSender] = useState("");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<{ msg: string; kind: "ok" | "err" } | null>(null);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [modeInfo, setModeInfo] = useState<MailModeSettings | null>(null);
  const [mode, setMode] = useState("Redirect");
  const [pilotText, setPilotText] = useState("");
  const [confirmLive, setConfirmLive] = useState(false);

  async function load() {
    try {
      const s = await invoke<EmailSenderSettings>("get_email_sender_settings", { userId });
      setLoaded(s);
      setTenantId(s.tenant_id);
      setClientId(s.client_id);
      setSender(s.sender);
      const m = await invoke<MailModeSettings>("get_mail_mode", { userId });
      setModeInfo(m);
      setMode(m.mode);
      setPilotText(m.pilot_list.join("\n"));
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    }
  }

  useEffect(() => {
    if (userId) load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [userId]);

  useReportAdminHints(
    "email-sender",
    loaded && !loaded.secret_saved ? ["No email secret is saved for this Windows account, so MMS cannot send emails from this PC yet."] : [],
  );

  async function save() {
    setBusy(true);
    setStatus(null);
    try {
      const msg = await tauriInvoke<string>("save_email_sender_settings", {
        userId,
        tenantId,
        clientId,
        sender,
        secret: secret.trim() ? secret : null,
      });
      setSecret("");
      setStatus({ msg, kind: "ok" });
      await load();
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    } finally {
      setBusy(false);
    }
  }

  async function removeSecret() {
    setBusy(true);
    setStatus(null);
    try {
      const msg = await invoke<string>("remove_email_sender_secret", { userId });
      setConfirmRemove(false);
      setStatus({ msg, kind: "ok" });
      await load();
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    } finally {
      setBusy(false);
    }
  }

  async function saveMode() {
    if (mode === "Live" && modeInfo?.mode !== "Live" && !confirmLive) {
      setConfirmLive(true);
      return;
    }
    setBusy(true);
    setStatus(null);
    try {
      const pilotList = pilotText.split(/[\s,;]+/).map((a) => a.trim()).filter(Boolean);
      const msg = await invoke<string>("set_mail_mode", { userId, mode, pilotList });
      setConfirmLive(false);
      setStatus({ msg, kind: "ok" });
      await load();
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    } finally {
      setBusy(false);
    }
  }

  async function sendTest() {
    setBusy(true);
    setStatus(null);
    try {
      const msg = await invoke<string>("send_test_connection_email", { userId });
      setStatus({ msg, kind: "ok" });
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    } finally {
      setBusy(false);
    }
  }

  const label: CSSProperties = { display: "flex", flexDirection: "column", gap: 4, fontSize: 13 };
  const hint: CSSProperties = { fontSize: 12, opacity: 0.7 };

  return (
    <div style={{ maxWidth: 640, display: "flex", flexDirection: "column", gap: 14 }}>
      {status && <div className={`toast ${status.kind}`}>{status.msg}</div>}

      <div className="panel adm-lift" style={{ padding: 18, display: "flex", flexDirection: "column", gap: 12 }}>
        <h3 style={{ margin: 0 }}>Tenant 2 app (MMS Mailer)</h3>
        <label style={label}>
          Directory (tenant) ID
          <input value={tenantId} onChange={(e) => setTenantId(e.target.value)} spellCheck={false} autoComplete="off" placeholder="from the Runbook" />
        </label>
        <label style={label}>
          Application (client) ID
          <input value={clientId} onChange={(e) => setClientId(e.target.value)} spellCheck={false} autoComplete="off" placeholder="from the Runbook" />
        </label>
        <label style={label}>
          Sender address
          <input value={sender} onChange={(e) => setSender(e.target.value)} spellCheck={false} autoComplete="off" />
          <span style={hint}>Must be on sprint-hq.com. Tenant 2 only allows the app to send as mms@sprint-hq.com.</span>
        </label>
      </div>

      <div className="panel adm-lift" style={{ padding: 18, display: "flex", flexDirection: "column", gap: 12 }}>
        <h3 style={{ margin: 0 }}>Client secret</h3>
        <div style={{ fontSize: 13 }}>
          {loaded?.secret_saved
            ? <>Secret saved on {when(loaded.secret_saved_at) || "an earlier date"} for this Windows account. It cannot be shown again.</>
            : <>No secret saved for this Windows account.</>}
        </div>
        {loaded?.secret_note && <div className="toast err">{loaded.secret_note}</div>}
        <label style={label}>
          {loaded?.secret_saved ? "Replace the secret (leave empty to keep it)" : "Paste the secret Value from the IT vault"}
          <input
            type="password"
            value={secret}
            onChange={(e) => setSecret(e.target.value)}
            autoComplete="new-password"
            spellCheck={false}
            placeholder="••••••••"
          />
          <span style={hint}>Kept only in Windows Credential Manager on this PC. Never in the MMS database, backups or support bundles.</span>
        </label>
        {loaded?.secret_saved && !confirmRemove && (
          <button className="ghost" disabled={busy} onClick={() => setConfirmRemove(true)} style={{ alignSelf: "flex-start" }}>
            Remove secret from this PC
          </button>
        )}
        {confirmRemove && (
          <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
            <span style={{ fontSize: 13 }}>MMS will stop sending emails from this PC until the secret is entered again.</span>
            <button disabled={busy} onClick={removeSecret}>Yes, remove</button>
            <button className="ghost" disabled={busy} onClick={() => setConfirmRemove(false)}>Cancel</button>
          </div>
        )}
      </div>

      <div>
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
          <button disabled={busy || !userId} onClick={save}>{busy ? "Working…" : "Save"}</button>
          <button className="ghost" disabled={busy || !userId || !loaded?.secret_saved} onClick={sendTest}
            title={loaded?.secret_saved ? "Sends one email to your own MMS address" : "Save the secret first"}>
            Send test email
          </button>
          <span style={hint}>Sends one email to your own MMS user address, straight away.</span>
        </div>
      </div>

      <div className="panel adm-lift" style={{ padding: 18, display: "flex", flexDirection: "column", gap: 12 }}>
        <h3 style={{ margin: 0 }}>Mail mode</h3>
        <div style={{ fontSize: 13 }}>
          Now: <b>{modeInfo?.mode ?? "…"}</b>{modeInfo?.changed_at ? ` (since ${when(modeInfo.changed_at)})` : " (default for new installs)"}
        </div>
        <div role="radiogroup" aria-label="Mail mode" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
          {MODES.map((m) => (
            <label key={m.value} style={{ display: "flex", gap: 8, alignItems: "flex-start", fontSize: 13 }}>
              <input type="radio" name="mail-mode" checked={mode === m.value} onChange={() => { setMode(m.value); setConfirmLive(false); }} />
              <span>{m.text}</span>
            </label>
          ))}
        </div>
        {mode === "Allow-list" && (
          <label style={label}>
            Pilot list (one address per line)
            <textarea rows={4} value={pilotText} onChange={(e) => setPilotText(e.target.value)} spellCheck={false} />
          </label>
        )}
        <span style={hint}>
          In every mode MMS only sends to {modeInfo?.allowed_domains.join(", ") ?? "the allowed domains"}. Every change is logged with who and when.
        </span>
        {confirmLive && (
          <div className="toast err">Live sends real emails to real users. Click Save mail mode again to confirm.</div>
        )}
        <div>
          <button disabled={busy || !userId} onClick={saveMode}>{confirmLive ? "Yes, switch to Live" : "Save mail mode"}</button>
        </div>
      </div>
    </div>
  );
}

export default EmailSender;
