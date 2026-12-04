# Brief B – build step 37: email steps in the app log

Paste: `Read e2e/briefs/BRIEF_B_email_log.md and follow it, one phase at a time.`

## Goal (checklist step 37, B14)

Write one line to the MMS app log for every email step, so a Help → Send to IT bundle shows what happened to each email. **No message body, no subject, no secret, no token and no full addresses ever appear in the log.**

Log lines (use the existing `crate::diag::write_lines`, same style as the existing `WARN EMAIL queue failed` line):

| When | Level | Content |
|---|---|---|
| Queued (`queue_workflow_email`, `send_admin_test_email`) | INFO | outbox id, event, status after Mail mode (Queued / Dry run / Check needed / Not on pilot list), mail mode, recipient **domains** only with counts (for example `to=sprint-ae.com x1; cc=sprint-iq.com x1`), is_test |
| Send attempt start (`process_one`) | INFO | outbox id, attempt number |
| Sent | INFO | outbox id, attempt number, duration in ms |
| Failed or retry scheduled | WARN | outbox id, attempt number, retryable yes/no, next attempt time, the already-safe short reason (`SendError.message`, which never contains the secret or token) |
| Interrupted send held at start-up (`hold_interrupted_sends`) | WARN | how many rows became Check needed |
| Retry / Cancel / Pause / Resume / Mail mode change (Administrator actions) | INFO | outbox id or setting, new value, user id |
| Send test email (direct connection test) | INFO | result only (sent / failed + short reason), recipient domain |

Rules: a helper such as `fn domains(list) -> String` that keeps only the part after `@`; the log must never fail an action (ignore write errors); keep it short (one line per step).

Then show the lines in the Support viewer: check whether the existing Support viewer / Action replay already shows app-log lines from the bundle. If it does, nothing more is needed; if not, propose (do not build without OK) the smallest change.

## Phases

- **Phase 0 – plan.** Read `mail.rs`, `diag.rs` (write_lines, log location, what goes into a support bundle and how the bundle filters it) and the Support viewer. Propose the exact list of log lines and the functions you will touch. **Stop and wait for "approved".**
- **Phase 1 – code.** Make only the approved changes in `mail.rs` (and `diag.rs` only if approved). Keep CRLF. Run `cargo test --lib mail::`.
- **Phase 2 – tests.** Add checks to `tests/email_part1.rs` (or a new test file) on the Dry run copy: after a full walk, read the test folder's log and prove that (a) each queued email has a Queued line, (b) no line contains an `@` followed by a local part (no full address), any subject text, any body text, or anything that looks like a secret or token; (c) a simulated failure writes a WARN line with the safe reason. Re-run `email_part1_main`, `email_part1_restart` and `cargo test --lib mail::`; all previous checks must still pass.
- **Phase 3 – Jess's check.** Give Jess numbered steps: send one Plain test email from the Outbox, wait for Sent, Help → Send to IT, open the bundle in Administration → Help & diagnostics → Support viewer, find the email lines. Look for: the Queued, attempt and Sent lines with domains only. Then the report (`e2e/results/BRIEF_B_SUMMARY.md`).

## Hard rules – never break these

1. **Never commit, push or change git history** (no commit, push, rebase, reset, stash, checkout or restore of tracked files). Read-only git commands (status, diff, log) are fine. Jess runs every git command that changes anything.
2. **Never print, log or write the database encryption key** (`DB_ENCRYPTION_KEY` in `src/desktop/src-tauri/src/lib.rs`) or the client secret. Never call `read_client_secret`, never open Windows Credential Manager entries, never ask Jess to paste the secret into the chat.
3. **Never open or change the real database** `src/desktop/src-tauri/assets.db` directly. Automated tests work on copies under `e2e/run/`. Check the real file's size, modified time and SHA-256 before and after any run and report them.
4. **No real email from your own code or tests.** Tests use Mail mode `Dry run` on a copy. Real emails are only sent by Jess, through the MMS screens, in Mail mode **Allow-list** with the pilot list limited to the four test mailboxes (jbritanico@sprint-ae.com, qhse@sprint-iq.com, newpptest@sprint-pk.com, testuser@albinalisprint-ksa.com). **Never switch any database to Live.** Some MMS test users carry real colleagues' addresses.
5. **Do not change app behaviour without Jess's OK.** Propose each app change (file, function, what and why), wait for "approved", then make only that change. Test-only files (`src/desktop/src-tauri/tests/`, `e2e/`) are fine to add.
6. **No new libraries** and nothing installed without asking (say what and why).
7. Keep each file's existing line endings (CRLF / LF).
8. Do not open or change `.aura/`, `.mcp.json` or anything in Jess's Downloads folder.
9. **Never run commands that change Microsoft 365, Entra or Exchange** (tenant 1 or tenant 2). You may write scripts for Jess or the tenant admin to review and run themselves.
10. Work **one phase at a time**: after each phase stop, show the results, and wait for Jess to say "continue".

## Context

- Repo `C:\Users\JessBritanico\Documents\GitHub\MMS-fresh`, branch `beta-0.9`. App: `src/desktop` (Tauri 2, React, Rust + rusqlite with bundled SQLCipher). Email code: `src/desktop/src-tauri/src/mail.rs`; hooks in `lib.rs`; screens `src/desktop/src/features/administration/EmailSender.tsx` and `Outbox.tsx`.
- Email design: an outbox table (`email_outbox`) on each laptop; a worker sends Queued emails every 20 s through Microsoft Graph as mms@sprint-hq.com (tenant 2 app "MMS Mailer", client secret in Windows Credential Manager); Mail modes Dry run / Redirect / Allow-list / Live; every non-Live email is marked `[TEST MESSAGE FROM MMS 2.0]`; retries with back-off up to 8 tries; a send interrupted by a closed MMS becomes `Check needed`; Administration → Email → Outbox has Retry, Cancel, Pause and Send a test email.
- Existing automated tests: `cargo test --lib mail::` (23), `cargo test --test email_part1 email_part1_main -- --ignored --nocapture` then `email_part1_restart` (596 checks), `cargo test --test mri_matrix_backend -- --ignored --nocapture` (93 Pass, 4 known Fail S4/G6/G3/S5, 7 UI only). Results in `e2e/results/`. See `e2e/EMAIL_TESTS_BRIEF.md` and `e2e/results/EMAIL_SUMMARY.md`.
- Checklist numbers are the "MMS Email Notifications" checklist, Part 1. Jess pastes your summaries to Claude (claude.ai), which ticks the checklist and updates the runbook. Do not edit the checklist yourself.

## Report at the end

Write `e2e/results/BRIEF_B_SUMMARY.md` (CRLF, like the other results files) with: what was done per checklist item, Pass / Fail / Blocked / Needs Jess, evidence, proposed fixes not applied, files changed or added (for Jess to commit), and the safety confirmation (real database unchanged, no secret or key touched, no email sent by you, no tenant change).
