# MMS email notifications Part 1: automatic test results

Run on 4 Dec 2026, branch `beta-0.9` at `6455610` plus the approved 33.5 fix (below), by Claude Code following `e2e/EMAIL_TESTS_BRIEF.md`.
Per-item details, all checks and the outbox values seen: `e2e/results/email_part1.csv`.

## Result

**17 checklist items: 17 Pass, 0 Fail, 0 Blocked** (after the approved 33.5 fix; the first run had 16 Pass, 1 Fail).

| Item | Result | In short |
|---|---|---|
| 69 | Pass | `mri_matrix_backend.rs` and `prep_clean_db.rs` compile again; only new inputs added, no check changed |
| 40 (B15) | Pass | Submit, endorse, decide, assign, verify and close return the same messages and save the same data as before, in Dry run |
| 41 (T1) | Pass | Each of the 10 events: exactly one Dry run row per action, right To / Cc / subject / text; nothing Queued, Sending or Sent |
| 33.1 | Pass | 8.1 to the Job Supervisors covering the unit's country; one limited to another country is left out |
| 33.2 | Pass | 8.2 to the assigned reviewer, "(2 faults)" |
| 33.3 | Pass | 8.3 to the operator, Cc the person asked to acknowledge; no Cc and no acknowledge line when there is none |
| 33.4 | Pass | 8.4 to the reviewer, Cc the manager who sent it |
| 33.5 | Pass (after fix) | 8.5 to the new assignee, only when the person changes; also when the person changes twice within the same second |
| 33.6 | Pass | 8.6 to the operator + Job Supervisors; says "The unit is back to Green.", matching the real tag |
| 33.7 | Pass | 8.7 to the operator |
| 33.8 | Pass | 8.8 to the operator; one row per editor per report per day after several edits; none for the operator's own edits |
| 33.9 | Pass | 8.9 to the Maintenance Manager / FSM users covering the unit's country; one "recorded" and one "revoked" row; none for an automatic close |
| 33.10 | Pass | 8.10 Submitted to the endorse holders, Endorsed to the approve holders, Rejected / Approved to the submitter; Administrator never a recipient |
| 33.11 | Pass | Every action gives the same result and data with `email_outbox` missing or locked; the email problem is only logged |
| 42 (T3) | Pass | Repeats leave one row; two separate reminders leave two |
| 43 (T5), code part | Pass | A retryable failure leaves the row Queued with a later `next_attempt_at`; still Queued after the database is reopened in a new process |
| 44 (A23), code part | Pass | Sending -> Check needed -> Retry (Queued, 0 attempts) -> Cancel (Cancelled); neither works on a Sent row |
| 46 (A25), adapted | Pass | Every non-Administrator is refused by all 6 commands (plus Retry, Cancel, Pause); nothing queued, no setting changed |
| A29 | Pass | The duplicate-send guard holds (from 42 and 44), and since the 33.5 fix it no longer drops a legitimate email to a new assignee |

Out of scope, not attempted (brief section 1): 36, 37-39, 45, 47-50 and the admin / tenant items.

## 33.5: failure found and fixed (approved by Jess, option a)

- **Seen on the first run:** the reviewer named Disantha as the rectifier and, in the same second, the repair was changed to Abdulla. Disantha got the 8.5 row; Abdulla got none. Both changes were saved correctly; only the email was missing.
- **Cause:** the 8.5 dedupe key was `repair-assigned:mri_rectification:<id>:<assigned_at>`. MMS keeps `assigned_at` in whole seconds and the key did not include the person, so the second assignment looked like a repeat and `INSERT OR IGNORE` dropped it.
- **Fix applied:** `src/desktop/src-tauri/src/mail.rs`, `compose_repair_assigned` only: the step is now the assignment time plus the assignee's user id, `format!("{}:{}", assigned_at, assignee id)`. No other app change; CRLF kept.
- **Re-test:** the same-second check now gives two rows (Disantha, Abdulla, both assigned at the same second). The normal cases still pass: a change of person more than a second later emails the new person, and saving the same person again sends nothing (no new row).

## Decisions recorded

- **MOC exemption closed automatically:** when a repair is verified and the unit goes back to Green, MMS sets an Active exemption to Closed by itself. Decision (4 Dec 2026): **no separate email** for this (Manual 6.1.5). Nothing was added to the app; the test now checks that no email is queued when it happens.

## Other things worth knowing

1. **Backend matrix (item 40):** 93 Pass, 4 Fail, 7 UI only, compared with 97 Pass, 7 UI only on 7 Nov (re-run after the 33.5 fix: every case and check identical to the run before it). None of the 4 is caused by email:
   - S4 and G6: the Administrator now holds review / approval permissions. App change `40adcb8` (24 Nov, "Administrator full access (Tier 0)").
   - G3: the report header can no longer be edited after submit. App change `f974493` (23 Nov, FB-006).
   - S5: the Calendar days (CA) trigger shows 27, the days since the 7 Nov starting database was made; on 7 Nov the run was the same day.
   - Suggested: update the matrix expectations for S4, G6, G3; for S5 either re-run `prep_clean_db` or accept the day count. The matrix run itself created 46 outbox rows, all Dry run with 0 attempts.
2. **33.11 method:** each action was run three times from the same state: with `email_outbox` renamed away and with every insert to it refused (both inside a savepoint that was rolled back), then for real. Results and workflow data (reports, faults, repairs, tags, exemptions, reminders, change log, templates) were identical. 32 "WARN EMAIL queue failed" lines were written to the test folder's log during these probes, as designed. `approve_mri_template` opens its own transaction, so it was instead checked on two further versions of the COILED TUBING UNIT template, one approved with the table missing and one with it locked.
3. **The 10 events were covered in one walk** on a new ASSET1 report (Ball Valves Critical + Agitator Moderate), then the template workflow on new versions of PUMP UNIT and COILED TUBING UNIT.

## What in the brief was wrong or unclear

- **Paths:** the code is in `src/desktop/src-tauri/`, not `src-tauri/`.
- **Batch 3 emails:** already committed in `6455610`, not "uncommitted".
- **`include!` / `mod` problem (section 3):** did not occur; `mod bundle; mod diag; mod mail;` resolve from the test as they are.
- **Unit tests:** `cargo test --lib mail::` runs **23** tests, not 22. All pass.
- **"One test function per checklist item":** the app caches one database connection per process and the steps depend on each other, so the checks run as one ordered test (`email_part1_main`) with one step function per item (`c33_4_fault_reminder`, `c41_dry_run_all_events`, `c42` checks inside each step, `c43_retry_after_failure`, `c44_crash_hold`, `c46_admin_only`, ...). A second test, `email_part1_restart`, runs in its own process so 43 really reopens the database.
- **33.4 subject:** in Dry run every subject starts with `[TEST MESSAGE FROM MMS 2.0]`, so the subject is `[TEST MESSAGE FROM MMS 2.0] Reminder: fault review waiting on MR-I report #N`. The same applies to all events; the tests expect the prefix and the TEST MESSAGE first line of the body.
- **No RSDM user in the starting database:** to test 8.10 "Endorsed" and the 8.1 / 8.9 country rules, six test users were added through the app's own `create_app_user` / `set_user_country_access` / `update_app_user`, with made-up addresses (`mms-e2e-*@sprint-ae.com`), in the test copy only.
- **33.4 "the manager who sent it":** only users holding `mri.approve` can send a reminder (FSM, RSDM, Administrator). The test used the RSDM test user.
- **33.9 order:** a revoke must happen while the unit is still Red or Yellow; after verification the exemption is already Closed (see Decisions above).

## Test counts (final run, after the 33.5 fix)

- `cargo test --lib mail::`: **23 passed, 0 failed.**
- `email_part1_main` + `email_part1_restart`: **596 checks, 596 ok, 0 failed.** (One more than the first run's 595: the new check that no email is sent when an exemption closes automatically.)
- `mri_matrix_backend`: 93 Pass, 4 Fail (above), 7 UI only.
- `prep_clean_db`: compiles; **not run**, as agreed, because it rebuilds `e2e/run/assets.start.db`.

How to run again (from `src/desktop/src-tauri`):

```
cargo test --lib mail::
cargo test --test email_part1 email_part1_main -- --ignored --nocapture
cargo test --test email_part1 email_part1_restart -- --ignored --nocapture
cargo test --test mri_matrix_backend -- --ignored --nocapture
```

## Safety confirmation

- **No email was sent.** Mail mode was set to Dry run (through `set_mail_mode`) and the outbox was paused before the first action. `send_email`, `process_one`, `start_outbox_worker` and `send_test_connection_email` were never called. At the end every one of the 26 outbox rows is Dry run with 0 attempts; nothing is Queued, Sending or Sent. The 43 / 44 fixture rows (made-up `@example.invalid` address) were never sent and were removed after their checks.
- **The real database was not modified.** `src/desktop/src-tauri/assets.db`: 18,223,104 bytes, modified 1 Dec 2026 3:37:54 PM, SHA-256 `73A6BE8B24298DD0582E7065832D70048DB8AB1F00934859E550759524E76C7E`, the same before and after every run. All work was on copies under `e2e/run/` (`email/` and `rust/`).
- **The secret was not touched.** `read_client_secret` and `remove_email_sender_secret` were never called. `save_email_sender_settings` and `get_email_sender_settings` were only called as non-Administrators (refused before Windows Credential Manager is opened) and never with a secret.
- **No encryption key handled, no git changes, nothing installed.** The only app change is the approved one-line 33.5 fix in `mail.rs`.

## Files to commit

- `src/desktop/src-tauri/src/mail.rs` (33.5 fix)
- `src/desktop/src-tauri/tests/mri_matrix_backend.rs` (changed, item 69)
- `src/desktop/src-tauri/tests/prep_clean_db.rs` (changed, item 69)
- `src/desktop/src-tauri/tests/email_part1.rs` (new)
- `e2e/results/email_part1.csv` (new)
- `e2e/results/EMAIL_SUMMARY.md` (new)
- `e2e/results/phase1_backend.json` and `phase1_backend.md` (rewritten by the matrix run; keep the old 7 Nov versions instead if you prefer)
