# Brief A – hands-on email tests (Part 1: steps 43, 44, 45, 47, 48, 49)

Paste: `Read e2e/briefs/BRIEF_A_hands_on_tests.md and follow it, one phase at a time.`

## Goal

Help Jess run the email tests that need the real app, the real network, the real secret and real inboxes. **Jess performs every action in MMS, Windows and the tenant portals.** You prepare, explain one small step at a time, check evidence she gives you (screenshots, Outbox details, the MMS log), and record Pass / Fail. You never send, never touch the secret and never change the tenant.

Before every test: Mail mode is **Allow-list** with only the four test mailboxes, the Outbox is **not** paused, and there are no Queued rows left over (Cancel them).

| Step | Test | Pass when | Notes |
|---|---|---|---|
| **43** (T5) | Offline: Wi-Fi off → send 3 Plain test emails from Outbox → Send a test email (to the test mailboxes) → close MMS completely → reopen → Wi-Fi on, wait ~1 min | All 3 stay **Queued** while offline and after the restart, then become **Sent** and arrive **once each** | The code part already passed in Claude Code (retry survives restart). |
| **44** (A23) | Crash: send 1 test email; as soon as it shows **Sending**, end MMS in Task Manager; reopen | The row shows **Check needed**; Jess checks message trace (tenant 2) or the test inbox; **Retry** if it did not arrive, **Cancel** if it did; the inbox ends with exactly one copy | Catching "Sending" is hard because a send takes ~1 s. If it cannot be caught after a few tries, propose (do not build without OK) a debug-only delay. Note: the checklist mentions "Mark as sent"; MMS uses **Cancel** for that. |
| **45** (A24) | Wrong secret: Jess removes the secret (Email sender → Remove secret from this PC) and pastes a deliberately wrong value, sends a test email; then pastes the correct secret back and uses Retry | With the wrong secret the email becomes **Failed** at once with a readable reason (Microsoft sign-in refused the app, check the IDs and secret); after the right secret is back, **Retry** sends it once | MMS treats a wrong secret as not retryable (Failed, not waiting). The checklist says "waits"; record what MMS does and flag the difference. Jess types the secrets; you never see them. |
| **47** (T9) | (1) Send to a non-existent address on an allowed domain (for example nobody-test@sprint-ae.com, after adding it to the pilot list for the test). (2) Optional, tenant 2 admin only: temporarily remove the MMS Mailer RBAC role assignment, send, then restore it (checklist step 17.6) and Retry | (1) Outbox **Sent**; the bounce is visible in message trace (nobody reads mms@'s mailbox: no Full Access). (2) **Failed** with a 403 "check the Exchange RBAC role assignment" reason; after restoring, Retry sends once | Part (2) changes tenant 2: write the exact PowerShell (remove and restore) for the tenant admin to review; never run it yourself. Remove nobody-test@ from the pilot list afterwards. |
| **48** (T11) | Burst: 50 emails queued at once to the test mailboxes | All 50 arrive once each over a few minutes; nothing left Failed; any 429 was retried | There is no button for 50. Propose either (a) Jess sends 50 from the Test email panel, or (b) a **debug-only** helper (for example a hidden Outbox button behind `cfg(debug_assertions)`) that queues N plain test emails to the pilot list. Build (b) only after Jess approves; keep it out of release builds. |
| **49** (T12) | Delivery: one Plain test email to each test mailbox (one per allowed domain) | Each arrives in the **Inbox**, not Junk, from mms@sprint-hq.com; note any "External" banner | Jess opens each inbox; record what she reports. |

## Phases

- **Phase 0 – prepare.** Read `mail.rs` (send_email, outcome_after_attempt, hold_interrupted_sends, retry/cancel, test email) and confirm the expected behaviour for each test above. Find where the MMS app log is written on this PC (diag log folder) so Jess can share relevant lines. List anything in the table that does not match the code. Stop.
- **Phase 1 – one test at a time** in the order 49, 43, 44, 45, 47, 48. For each: give Jess numbered sub-steps (one short action each, with "Look for:"), wait for her evidence, then record the result. Stop after each test.
- **Phase 2 – report** (`e2e/results/BRIEF_A_SUMMARY.md` plus `e2e/results/hands_on_tests.csv` with columns `item, status, evidence, notes, date`).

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

Write `e2e/results/BRIEF_A_SUMMARY.md` (CRLF, like the other results files) with: what was done per checklist item, Pass / Fail / Blocked / Needs Jess, evidence, proposed fixes not applied, files changed or added (for Jess to commit), and the safety confirmation (real database unchanged, no secret or key touched, no email sent by you, no tenant change).
