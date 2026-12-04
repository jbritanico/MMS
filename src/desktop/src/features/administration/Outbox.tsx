import { Fragment, useEffect, useState } from "react";
import { invoke } from "../../lib/ipc";
import { useCurrentUser } from "../../lib/currentUser";
import { useReportAdminHints, useReportAdminKpis } from "./AdminIsoGuide";

// Administration -> Email -> Outbox (Administrator only, step 35).
// Every email MMS has queued: status, who it went (or would have gone) to, and why it is held.

interface OutboxRow {
  id: number;
  event: string;
  record_type: string | null;
  record_id: string | null;
  to: string[];
  cc: string[];
  bcc: string[];
  would_have_gone_to: string | null;
  subject: string;
  body: string;
  status: string;
  mail_mode: string;
  is_test: boolean;
  attempts: number;
  next_attempt_at: string | null;
  last_error: string | null;
  created_by: string | null;
  created_at: string;
  sent_at: string | null;
}

interface OutboxView {
  rows: OutboxRow[];
  counts: [string, number][];
  paused: boolean;
  mail_mode: string;
}

const FILTERS = ["All", "Queued", "Sending", "Sent", "Failed", "Check needed", "Not on pilot list", "Dry run", "Cancelled"];

function when(v: string | null | undefined): string {
  if (!v) return "";
  const n = Number(v);
  return Number.isFinite(n) && n > 1e9 ? new Date(n * 1000).toLocaleString() : v;
}

function tone(status: string): string {
  if (status === "Sent") return "ob-ok";
  if (status === "Failed" || status === "Check needed" || status === "Not on pilot list") return "ob-look";
  return "ob-muted";
}

interface SimEvent { code: string; label: string; }

function splitAddrs(v: string): string[] {
  return v.split(/[\s,;]+/).map((a) => a.trim()).filter(Boolean);
}

function TestEmailPanel({ userId, onSent }: { userId: number; onSent: () => void }) {
  const [openPanel, setOpenPanel] = useState(false);
  const [events, setEvents] = useState<SimEvent[]>([]);
  const [to, setTo] = useState("");
  const [cc, setCc] = useState("");
  const [bcc, setBcc] = useState("");
  const [kind, setKind] = useState("plain");
  const [reportId, setReportId] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ msg: string; kind: "ok" | "err" } | null>(null);

  useEffect(() => {
    if (openPanel && userId && events.length === 0) {
      invoke<SimEvent[]>("get_test_email_events", { userId }).then(setEvents).catch(() => {});
    }
  }, [openPanel, userId, events.length]);

  async function send() {
    setBusy(true);
    setMsg(null);
    try {
      const r = await invoke<string>("send_admin_test_email", {
        userId,
        to: splitAddrs(to),
        cc: splitAddrs(cc),
        bcc: splitAddrs(bcc),
        event: kind === "plain" ? null : kind,
        reportId: kind === "plain" ? null : Number(reportId) || null,
      });
      setMsg({ msg: r, kind: "ok" });
      onSent();
    } catch (err) {
      setMsg({ msg: String(err), kind: "err" });
    } finally {
      setBusy(false);
    }
  }

  const field = { display: "flex", flexDirection: "column" as const, gap: 4, fontSize: 13 };
  return (
    <div className="panel adm-lift" style={{ padding: 14, display: "flex", flexDirection: "column", gap: 10, maxWidth: 720 }}>
      <button className="ghost" style={{ alignSelf: "flex-start" }} onClick={() => setOpenPanel(!openPanel)} aria-expanded={openPanel}>
        {openPanel ? "Hide test email" : "Send a test email…"}
      </button>
      {openPanel && (
        <>
          {msg && <div className={`toast ${msg.kind}`}>{msg.msg}</div>}
          <label style={field}>To<input value={to} onChange={(e) => setTo(e.target.value)} spellCheck={false} placeholder="name@sprint-ae.com" /></label>
          <label style={field}>Cc<input value={cc} onChange={(e) => setCc(e.target.value)} spellCheck={false} /></label>
          <label style={field}>Bcc<input value={bcc} onChange={(e) => setBcc(e.target.value)} spellCheck={false} /></label>
          <label style={field}>
            What to send
            <select value={kind} onChange={(e) => setKind(e.target.value)}>
              <option value="plain">Plain test message</option>
              {events.map((ev) => <option key={ev.code} value={ev.code}>Simulate: {ev.label}</option>)}
            </select>
          </label>
          {kind !== "plain" && (
            <label style={field}>
              MR-I report number
              <input value={reportId} onChange={(e) => setReportId(e.target.value.replace(/[^0-9]/g, ""))} inputMode="numeric" style={{ maxWidth: 160 }} />
              <span style={{ fontSize: 12, opacity: 0.7 }}>The real email for that report is built, but it goes only to the addresses above, marked TEST MESSAGE FROM MMS 2.0.</span>
            </label>
          )}
          <span style={{ fontSize: 12, opacity: 0.7 }}>Separate several addresses with commas. Only sprint-ae.com, sprint-iq.com, sprint-pk.com and albinalisprint-ksa.com are allowed; at most 20 in total.</span>
          <div><button disabled={busy || !to.trim()} onClick={send}>{busy ? "Sending…" : "Send test email"}</button></div>
        </>
      )}
    </div>
  );
}

function Outbox() {
  const { user } = useCurrentUser();
  const userId = user?.id ?? 0;
  const [filter, setFilter] = useState("All");
  const [view, setView] = useState<OutboxView | null>(null);
  const [open, setOpen] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<{ msg: string; kind: "ok" | "err" } | null>(null);
  const [confirmRetry, setConfirmRetry] = useState<number | null>(null);

  async function load() {
    if (!userId) return;
    try {
      setView(await invoke<OutboxView>("get_outbox", { userId, status: filter, limit: 200 }));
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    }
  }

  useEffect(() => {
    load();
    const t = setInterval(load, 10000);
    return () => clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [userId, filter]);

  const count = (s: string) => view?.counts.find(([k]) => k === s)?.[1] ?? 0;
  const total = view?.counts.reduce((a, [, n]) => a + n, 0) ?? 0;
  const needsLook = count("Failed") + count("Check needed") + count("Not on pilot list");
  useReportAdminHints("email-outbox", [
    ...(view?.paused ? ["The outbox is paused: nothing is being sent."] : []),
    ...(needsLook ? [`${needsLook} email${needsLook === 1 ? "" : "s"} need a look (Failed, Check needed or Not on pilot list).`] : []),
  ]);
  useReportAdminKpis("email-outbox", [
    { label: "waiting to send", value: count("Queued") + count("Sending"), tone: "blue" },
    { label: "sent", value: count("Sent"), tone: "ok" },
    { label: "need a look", value: needsLook, tone: needsLook ? "look" : "ok" },
  ]);

  async function act(cmd: string, args: Record<string, unknown>) {
    setBusy(true);
    setStatus(null);
    try {
      const msg = await invoke<string>(cmd, { userId, ...args });
      setStatus({ msg, kind: "ok" });
      setConfirmRetry(null);
      await load();
    } catch (err) {
      setStatus({ msg: String(err), kind: "err" });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
      <style>{OB_CSS}</style>
      {status && <div className={`toast ${status.kind}`} style={{ maxWidth: 720 }}>{status.msg}</div>}

      <div className="panel adm-lift" style={{ padding: 14, display: "flex", gap: 12, alignItems: "center", flexWrap: "wrap" }}>
        <span style={{ fontSize: 13 }}>
          Mail mode: <b>{view?.mail_mode ?? "…"}</b> · Outbox: <b>{view?.paused ? "Paused" : "Sending"}</b>
        </span>
        <button className={view?.paused ? "" : "ghost"} disabled={busy || !view} onClick={() => act("set_outbox_paused", { paused: !view?.paused })}>
          {view?.paused ? "Resume outbox" : "Pause outbox"}
        </button>
        <button className="ghost" disabled={busy} onClick={load}>Refresh</button>
      </div>

      <TestEmailPanel userId={userId} onSent={load} />

      <div className="ob-filters" role="tablist" aria-label="Filter by status">
        {FILTERS.map((f) => {
          const n = f === "All" ? total : count(f);
          return (
            <button key={f} role="tab" aria-selected={filter === f} className={`ob-chip ${filter === f ? "on" : ""}`} onClick={() => setFilter(f)}>
              {f} <span className="ob-n">{n}</span>
            </button>
          );
        })}
      </div>

      <div style={{ overflowX: "auto" }}>
        <table className="ob-table">
          <thead>
            <tr><th>#</th><th>Created</th><th>Event</th><th>Subject</th><th>To</th><th>Status</th><th>Tries</th><th></th></tr>
          </thead>
          <tbody>
            {view?.rows.length === 0 && (
              <tr><td colSpan={8} style={{ opacity: 0.7 }}>No emails{filter !== "All" ? ` with status ${filter}` : ""}.</td></tr>
            )}
            {view?.rows.map((r) => (
              <Fragment key={r.id}>
                <tr className={open === r.id ? "ob-open" : ""} onClick={() => setOpen(open === r.id ? null : r.id)} style={{ cursor: "pointer" }}>
                  <td>{r.id}</td>
                  <td>{when(r.created_at)}</td>
                  <td>{r.event}{r.record_id ? ` · ${r.record_id}` : ""}</td>
                  <td>{r.subject}</td>
                  <td>{[...r.to, ...r.cc].join(", ") || "—"}</td>
                  <td><span className={`ob-st ${tone(r.status)}`}>{r.status}</span></td>
                  <td>{r.attempts}</td>
                  <td onClick={(e) => e.stopPropagation()} style={{ whiteSpace: "nowrap" }}>
                    {(r.status === "Failed" || r.status === "Check needed") && (
                      confirmRetry === r.id
                        ? <button disabled={busy} onClick={() => act("retry_outbox_email", { id: r.id })}>Yes, retry</button>
                        : <button className="ghost" disabled={busy} onClick={() => setConfirmRetry(r.id)}>Retry</button>
                    )}
                    {["Queued", "Failed", "Check needed", "Not on pilot list", "Dry run"].includes(r.status) && (
                      <button className="ghost" disabled={busy} onClick={() => act("cancel_outbox_email", { id: r.id })}>Cancel</button>
                    )}
                  </td>
                </tr>
                {confirmRetry === r.id && (
                  <tr><td colSpan={8} className="ob-warn">
                    {r.last_error?.startsWith("MMS closed while")
                      ? "MMS closed while this email was being sent, so it may already have arrived. Check message trace (tenant 2) or the test inbox first. Retry only if it is not there."
                      : "Retry sends this email again to the addresses shown."}
                  </td></tr>
                )}
                {open === r.id && (
                  <tr><td colSpan={8} className="ob-detail">
                    <dl>
                      <dt>Status</dt><dd>{r.status}{r.next_attempt_at && r.status === "Queued" ? ` · next try ${when(r.next_attempt_at)}` : ""}{r.sent_at ? ` · sent ${when(r.sent_at)}` : ""}</dd>
                      {r.last_error && (<><dt>Reason</dt><dd>{r.last_error.replace(/\b(\d{10})\b/g, (m) => when(m))}</dd></>)}
                      <dt>To</dt><dd>{r.to.join(", ") || "—"}</dd>
                      {r.cc.length > 0 && (<><dt>Cc</dt><dd>{r.cc.join(", ")}</dd></>)}
                      {r.bcc.length > 0 && (<><dt>Bcc</dt><dd>{r.bcc.join(", ")}</dd></>)}
                      {r.would_have_gone_to && (<><dt>Would have gone to</dt><dd>{r.would_have_gone_to}</dd></>)}
                      <dt>Mode</dt><dd>{r.mail_mode}{r.is_test ? " · test email" : ""}</dd>
                      <dt>Caused by</dt><dd>{r.created_by ?? "—"}</dd>
                    </dl>
                    <pre className="ob-body">{r.body}</pre>
                  </td></tr>
                )}
              </Fragment>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

const OB_CSS = `
.ob-filters { display: flex; flex-wrap: wrap; gap: 6px; }
.ob-chip { font-size: 12px; padding: 4px 10px; border-radius: 999px; border: 1px solid var(--border); background: transparent; color: inherit; cursor: pointer; }
.ob-chip.on { border-color: currentColor; font-weight: 600; }
.ob-n { opacity: 0.7; margin-left: 4px; }
.ob-table { border-collapse: collapse; width: 100%; font-size: 12.5px; }
.ob-table th, .ob-table td { border-bottom: 1px solid var(--border); padding: 6px 8px; text-align: left; vertical-align: top; }
.ob-table th { color: var(--text-soft); font-weight: 600; }
.ob-table td button { font-size: 12px; padding: 3px 8px; margin-right: 4px; }
.ob-st { font-weight: 600; }
.ob-ok { color: #1f8a4c; }
.ob-look { color: #b45309; }
.ob-muted { color: var(--text-soft); }
.ob-detail dl { display: grid; grid-template-columns: max-content 1fr; gap: 4px 12px; margin: 4px 0 8px; }
.ob-detail dt { color: var(--text-soft); }
.ob-detail dd { margin: 0; overflow-wrap: anywhere; }
.ob-body { white-space: pre-wrap; font-family: inherit; font-size: 12.5px; margin: 0; padding: 8px; border: 1px solid var(--border); border-radius: 6px; }
.ob-warn { color: #b45309; font-size: 12.5px; }
`;

export default Outbox;
