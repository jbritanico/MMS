# Brief B: email steps in the app log (checklist step 37, B14)

Done on 4 Dec 2026, branch `beta-0.9`, by Claude Code following `e2e/briefs/BRIEF_B_email_log.md`.

## Result

| Item | Result | Evidence |
|---|---|---|
| **37 (B14)** email steps in the app log | **Pass** | Automated: 19 checks in `email_part1_main` (item 37 in `e2e/results/email_part1.csv`), all ok. Jess's check: a real Plain test email showed `EMAIL queued #18`, `EMAIL send attempt #18`, `EMAIL sent #18` in the Support viewer (bundle), with recipient domains only. |
| Support viewer shows the lines | **Pass** | Action replay now lists `EMAIL` lines (one-line change, approved). Confirmed by Jess. |
| Support bundle: no full address in any copied log | **Pass (code + unit test)** | Added after Jess's check (approved): every log file copied into a bundle is masked, including older files. A fresh bundle is optional to re-check: older log lines with addresses now show `*@domain`. |

## What MMS now writes (one line per step)

All lines are in the Support viewer format `<UTC time> <LEVEL> [rust] EMAIL ...`. Recipients appear only as domains with counts; never a full address, subject, body, secret or token. Writing the log never fails an action.

| Step | Level | Example |
|---|---|---|
| Queued (workflow email and the Administrator's test email) | INFO | `EMAIL queued #18 event=test-plain status=Queued mode=Allow-list to=sprint-ae.com x1 cc=- bcc=- refused=0 test=yes` |
| Send attempt | INFO | `EMAIL send attempt #18 try=1` |
| Sent | INFO | `EMAIL sent #18 try=1 ms=840` |
| Failed / retry scheduled | WARN | `EMAIL send failed #41 try=2 retryable=yes next=2026-12-04 09:15:45 UTC (in 120 s) status=Queued reason=Microsoft Graph is busy (503).` |
| Failed, not retryable | WARN | `EMAIL send failed #42 try=1 retryable=no next=none status=Failed reason=Tenant 2 refused to send as *@sprint-hq.com (403). ...` |
| Queue problem (never fails the action) | WARN | `EMAIL queue failed: event=report-closed record=6 error=...` (this line existed but could not be read by the Support viewer; now it can) |
| Interrupted send held at start-up | WARN | `EMAIL interrupted sends held as Check needed: 1` |
| Retry / Cancel / Pause / Resume | INFO | `EMAIL admin retry #41 -> Queued (user 1)`, `EMAIL admin cancel #41 -> Cancelled (user 1)`, `EMAIL outbox paused (user 1)` |
| Mail mode change | INFO | `EMAIL mail mode Dry run -> Allow-list, pilot list 4 (sprint-ae.com x1, sprint-iq.com x1, sprint-pk.com x1, albinalisprint-ksa.com x1) (user 1)` |
| Send test email (connection test) | INFO | `EMAIL connection test sent to=sprint-ae.com x1 (user 1)` or `EMAIL connection test failed (user 1): <masked reason>` |

Dropped by decision: B3 (a line when a repeat is ignored as already in the outbox).

## Changes made (all approved)

- `src/desktop/src-tauri/src/diag.rs`
  - `log_rust(level, msg)` and `utc_text(secs)`: Rust log lines in the Support viewer format.
  - `mask_addresses(s)`: keeps only the domain of any address; applied in `write_lines` to **every** log line (also fixes screen-side error lines that used to quote full addresses, for example "Not allowed: x@gmail.com").
  - Support bundle: each copied log file goes through `add_masked_log` (read, mask, add). The log files on disk are not changed.
  - Test `only_active_administrators` marked `#[ignore]` with a comment: it opens the real database (see Safety).
  - Unit tests: `log_lines_keep_only_the_domain_of_addresses`, `bundle_log_copies_keep_only_the_domain_and_disk_files_are_unchanged` (temporary folder only).
- `src/desktop/src-tauri/src/mail.rs`
  - B1 `domains()` and a safe reason (masked, at most 200 characters); B2 / B5 queued lines; B4 readable queue-failed line; B6 / B7 attempt start and `log_attempt_outcome` (Sent / failed); B8 start-up hold; B9 Retry, Cancel, Pause / Resume, Mail mode; B10 connection test.
  - `clear_token()` in `save_email_sender_settings` and `remove_email_sender_secret`: a changed or removed secret takes effect at once (also needed for Brief A test 45).
  - Check needed reason: "MMS closed while this email was being sent. Check message trace (tenant 2) or the test inbox before using Retry."
  - Unit test `log_shows_domains_and_counts_only`.
- `src/desktop/src/features/support/SupportViewer.tsx`: Action replay also shows `EMAIL` lines (one line).
- `src/desktop/src/features/administration/Outbox.tsx`: Retry confirmation now says "Check message trace (tenant 2) or the test inbox first."
- `src/desktop/src-tauri/tests/email_part1.rs`: new step `c37_email_log` (item 37); the CSV writer now reproduces the whole `email_part1.csv` (items 69 and 40 notes, 33.5 fix, 33.9 decision) on every run.

Line endings kept: Rust and TSX app files CRLF, `email_part1.rs` LF.

## Tests

- `cargo test --lib mail::`: **24 passed** (23 before + 1 new).
- `diag` tests, run by exact name: **4 passed** (log line masking, bundle log masking, bundle screen and backup masking, the existing backup safety filter). No other `diag` test was run after the incident below.
- `email_part1_main` + `email_part1_restart` on the Dry run copy: **615 checks, 0 failed** (596 before + 19 for item 37):
  - (a) all 26 outbox rows have exactly one `EMAIL queued` line with id, event, status, mode and domains; workflow `test=no`, Administrator test emails `test=yes`;
  - (b) no line has a full address, subject or body text of any row, the test marker text, or anything that looks like a secret or token;
  - (c) a simulated retryable failure and a simulated 403 write the expected WARN lines with the safe, masked reason; a simulated success writes the Sent line;
  - every log line is in the Support viewer format; lines for Mail mode, Pause, start-up hold, Retry and Cancel; none for refused non-Administrator actions; a screen-style error quoting an address is written as `*@gmail.com`.
- TypeScript type check (`tsc --noEmit`): passed.

## Follow-ups after Phase 3

Applied (approved 4 Dec 2026):

- **`screen.json` in a support bundle is masked.** Its recent errors can quote a full address (for example "Not allowed: x@gmail.com"); every string in it now keeps only the domain (`masked_screen_part`). The screen's own record in MMS is not changed.
- **Optional `backup.json` (off by default) is masked.** After the existing safety filter, every address in every value is cut to its domain (`filter_backup_for_bundle`): users' emails, outbox recipients, "would have gone to", and any address in other text. The bundle's list of what was left out says how many values were masked.
- Both work on the JSON values, not the text, so the parts stay valid JSON. Unit test `bundle_screen_and_backup_keep_only_the_domain` writes and re-reads a bundle in a temporary folder only (no database opened).
- With logs (above), every part that can quote an address is now masked. `report.json` (one MR-I report, optional) was not changed; it holds report data, not user email addresses.

Deferred (Jess, 4 Dec 2026):

1. **Rewrite `diag::only_active_administrators` to use a temporary database**, then remove `#[ignore]`. Until then it stays ignored, because it would open the developer's real `assets.db` and delete its users.

## Safety confirmation

- **No email was sent by me.** Tests ran only in Mail mode Dry run on the copy `e2e/run/email/assets.db` (all 26 rows Dry run, 0 attempts); no sending function was called. The one real email (#18) was sent by Jess through MMS in Allow-list.
- **Secret and encryption key not touched.** `read_client_secret` was never called; Windows Credential Manager was never opened; the key was never read or printed.
- **No tenant change and no git command that changes anything** (only read-only `git ls-files` / `check-ignore` / `status`).
- **Real database `src/desktop/src-tauri/assets.db`: changed once by me, by mistake.** During Phase 1 I ran `cargo test --lib diag::` without reading the tests first. The existing test `only_active_administrators` opened the real database (unit tests run from `src-tauri`) and tried `DELETE FROM app_users`; SQLite refused it (foreign key), so no user was deleted. Opening it ran MMS's normal start-up upgrade steps, which changed the file: modified 1 Dec 15:37:54 -> 4 Dec 13:05:09, SHA-256 `73A6BE8B...E76C7E` -> `B1E639C1...40C917`, size unchanged at 18,223,104 bytes. The file is not in git, so there was no copy. **Jess checked MMS afterwards: users and data intact.** The test is now ignored, and only `mail::` tests and exact-named pure tests are run in `src-tauri`.
- After that, the real database changed only when MMS itself ran (Jess's checks at 13:10 and 13:20; and at 13:23:06 `npm run tauri dev` rebuilt and restarted MMS by itself after the `diag.rs` edit). None of my test runs touched it: `email_part1` runs checked size, time and SHA-256 before and after (unchanged), and the `diag` / `mail::` unit tests run use only strings, a temporary folder or an in-memory database.

## Files for Jess to commit

- `src/desktop/src-tauri/src/diag.rs`
- `src/desktop/src-tauri/src/mail.rs`
- `src/desktop/src/features/support/SupportViewer.tsx`
- `src/desktop/src/features/administration/Outbox.tsx`
- `src/desktop/src-tauri/tests/email_part1.rs`
- `e2e/results/email_part1.csv`
- `e2e/results/BRIEF_B_SUMMARY.md`
