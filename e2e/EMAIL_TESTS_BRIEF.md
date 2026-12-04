# MMS email notifications (Part 1) – testing with Claude Code

Paste this file, or point Claude Code at it, as the first instruction of the session.
Repo: `C:\Users\JessBritanico\Documents\GitHub\MMS-fresh`, branch `beta-0.9` (code at 4ad7da4 plus the batch 3 emails, not yet committed).

## 1. Goal

Test, automatically and without sending any real email, the **Part 1 (emails from the MMS app)** checklist items that are **not yet ticked** and can be checked in code. Report Pass / Fail / Blocked per item with evidence. Jess will then do only the few checks that need a real inbox.

Checklist numbering below is the MMS Email Notifications checklist, Part 1. Event codes (8.x) are the step 8 answers.

### In scope

| Checklist | What to prove |
|---|---|
| **69** (follow-up P3) | Fix `src-tauri/tests/mri_matrix_backend.rs` and `src-tauri/tests/prep_clean_db.rs` so they compile again: only add the inputs the app functions gained since (for example `rectifier_user_id`, `assigned_technician_user_id`, `awaited_part`, `action_taken`, purge `user_id` / MOC reference / approver). **Do not change any check or expected result.** |
| **40** (B15) | The existing backend matrix still passes as before (run it, compare with the last results in `e2e/results/` if present), and one report walks submit → endorse → decide → assign repair → verify → close with Mail mode **Dry run**, every step working as before. |
| **41** (T1) | With Mail mode **Dry run**, each of the 10 events below creates exactly **one** outbox row with status `Dry run`, the right recipients, subject and text. Nothing reaches `Queued`, `Sending` or `Sent`. |
| **33.4** | 8.4 Fault reminder (`send_fault_reminder`): To = the fault's assigned reviewer; Cc = the manager who sent it; subject `Reminder: fault review waiting on MR-I report #N`. |
| **33.8** | 8.8 Report edited after submission (the FB-006 change log, `log_report_edit`): To = the operator who submitted; **one** row per editor per report per day even after several field edits; **no** row when the operator edits their own report. |
| **33.9** | 8.9 MOC exemption (`create_moc_exemption`, `revoke_moc_exemption`): To = active `Maintenance Manager / FSM` users covering the unit's country (country row match, or no country rows); one row for "recorded" and one for "revoked". |
| **33.10** | 8.10 Template workflow (`submit_`, `endorse_`, `reject_`, `approve_mri_template`): Submitted → users holding `mri_templates.endorse`; Endorsed → users holding `mri_templates.approve`; Rejected / Approved → the user who submitted it. The Administrator is **never** a recipient. |
| **33.11** | Every action above still returns the same success message and saves the same data as before; an email problem never makes an action fail. Prove it by also running each action once with the `email_outbox` table missing or locked on a copy, and checking the action still succeeds. |
| 33.1–33.3, 33.5–33.7 | Re-check once in Dry run (already tested by hand): 8.1 submitted → Job Supervisors for the unit's country; 8.2 escalated → assigned reviewer; 8.3 fault decision → operator, Cc acknowledger; 8.5 repair assigned → assignee, only when the person changes; 8.6 verified → operator + Job Supervisors, says whether the unit is back to Green; 8.7 closed → operator. |
| **42** (T3) | Duplicates: the same action saved twice (or the same notify called twice) leaves **one** row; two separate reminders on the same fault leave **two** rows (legitimate). |
| **43** (T5), code part only | A retryable failure leaves the row `Queued` with a later `next_attempt_at`; reopening the database ("restart") keeps it `Queued`. Use `outcome_after_attempt` and the database; **do not** go offline or send. Jess does the real offline test. |
| **44** (A23), code part only | A row left `Sending` becomes `Check needed` after `hold_interrupted_sends()`; `retry_outbox_email` puts it back to `Queued` with 0 attempts; `cancel_outbox_email` makes it `Cancelled`; neither works on a `Sent` row. |
| **46** (A25), adapted | There are no manual Send buttons (8.11–8.13 = No). Instead prove that a **non-Administrator** is refused by `get_outbox`, `send_admin_test_email`, `get_mail_mode`, `set_mail_mode`, `get_email_sender_settings`, `save_email_sender_settings`, and that nothing is queued. |
| **A29** (guard) | From the results of 42 and 44, state whether the duplicate-send guard holds. |

### Out of scope (do not attempt)

- **36** Pause outbox: already tested by hand on 1 Dec (Jess ticks it).
- **37** (B14) email steps in the app log, **38–39** (K9, K10) database key per laptop, **50** (K11): not built yet.
- **45** (A24) wrong secret, **47** (T9), **48** (T11) burst, **49** (T12) delivery: need real sending or tenant changes; Jess does these.
- Admin and tenant items (K1–K3, K6–K8, A28, A30, R9, go-live 63–66, follow-ups 67, 68, 70).

## 2. Hard rules – never break these

1. **No real email, ever.** Never call `send_email`, `process_one`, `start_outbox_worker`, `send_test_connection_email` or anything that reaches the network. Set `mail_mode` = `Dry run` in the test database's `email_settings` **before the first action**, and at the end assert that no row has status `Sending` or `Sent` and `attempts` is 0 everywhere. The real secret is in Windows Credential Manager on this PC: **never read, print or change it** (do not call `read_client_secret`, `save_email_sender_settings` with a secret, or `remove_email_sender_secret`).
2. **Never touch the real database** `src/desktop/src-tauri/assets.db`. Work on a copy under `e2e/run/` (for example copy `e2e/run/assets.start.db` to `e2e/run/email/assets.db`). Check the real file's size and modified time before and after and say so in the report.
3. **Never print, log or write the database encryption key** (`DB_ENCRYPTION_KEY` in `src-tauri/src/lib.rs`).
4. **Never commit, push or change git history** (no commit, push, rebase, reset, stash, checkout of tracked files). Jess runs git.
5. **Do not change app behaviour.** Only add or fix files under `src-tauri/tests/` (and `e2e/`). If a check fails because of an app bug, record Fail with what you saw and a proposed fix, and ask Jess before changing any app file.
6. **No new libraries** and nothing installed without asking.
7. Keep each file's existing line endings (CRLF / LF).
8. Do not open or change `.aura/`, `.mcp.json` or anything in Jess's Downloads folder.

## 3. How the code is laid out

- Email code: `src-tauri/src/mail.rs` (outbox, Mail mode, `queue_workflow_email`, `compose_*` and `notify_*` for each event, Outbox and Test email commands, `hold_interrupted_sends`, `outcome_after_attempt`). Hooks: `mail::notify_*` calls at the end of the workflow commands in `src-tauri/src/lib.rs`.
- Tables: `email_outbox` (one row per email; `dedupe_key` UNIQUE; `to_addresses` / `cc_addresses` / `bcc_addresses` are JSON arrays; `would_have_gone_to`, `status`, `mail_mode`, `is_test`, `attempts`, `next_attempt_at`, `last_error`, `created_by_user_id`), `email_settings` (`mail_mode`, `pilot_list`, `outbox_paused`, IDs), `email_mode_log`.
- Mail modes: `Dry run` (status Dry run), `Redirect` (default; only the person who acted), `Allow-list`, `Live`. Allowed domains: sprint-ae.com, sprint-iq.com, sprint-pk.com, albinalisprint-ksa.com; at most 20 recipients.
- The existing backend tests compile `lib.rs` into the test with `include!("../src/lib.rs")`. `lib.rs` declares `mod bundle; mod diag; mod mail;`. If the test no longer compiles because those modules are looked up next to the test file, fix it in the **test file only** (for example with `#[path]` attributes on wrapper modules, or another test-only approach) and explain what you did.
- The database path: in tests `db_path()` falls back to `assets.db` in the current folder (set it with `std::env::set_current_dir` before the first database call, as the existing test does). The connection is created once and cached.
- Users sign in by name; many commands take a name (`submitted_by`, `endorsed_by`, `closed_by`) and MMS finds the user's email by exact name. Some test users carry real colleagues' addresses: that is fine in Dry run, but never switch the test database to Live.

## 4. How to work

**Phase 0 – setup.** Report Rust / Cargo versions. Copy the starting database. Confirm which file the tests open.

**Phase 1 – make the old tests build (69).** Fix the two files, run `cargo test --test mri_matrix_backend -- --ignored --nocapture` (and `prep_clean_db` if it is meant to run), and report results versus before.

**Phase 2 – email tests.** Add a new test file `src-tauri/tests/email_part1.rs` (same `include!` approach). One test function per checklist item, named after it (for example `c33_4_fault_reminder`, `c41_dry_run_all_events`, `c42_duplicates`, `c44_crash_hold`). For each: set Dry run, perform the action through the real `#[tauri::command]` function, then read `email_outbox` and check status, recipients (`to_addresses`, `cc_addresses`, or `would_have_gone_to` in the other modes), subject, the key words in the body, and that the action's own result and data are unchanged. Run with `cargo test --test email_part1 -- --nocapture`. Also run `cargo test --lib mail::` (22 unit tests) at the end.

**Phase 3 – report.** Save in the repo:

- `e2e\results\email_part1.csv` – one row per checklist item: `item` (for example `33.4`), `status` (`Pass`, `Fail`, `Blocked`), `checks` (each check with ok / FAIL), `evidence` (outbox values seen), `notes`, `proposed fix`, `date`.
- `e2e\results\EMAIL_SUMMARY.md` – what passed and failed, the cause and proposed fix of each failure, anything in this brief that was wrong or unclear, the test counts, and confirmation that the real `assets.db` was not modified, no email was sent and the secret was not touched.

## 5. When done

Tell Jess the Pass / Fail / Blocked count, where the results are, and the files you changed or added (so she can commit them). Do not tick anything in the claude.ai checklist; Jess pastes the summary into the chat and the checklist is updated from it.
