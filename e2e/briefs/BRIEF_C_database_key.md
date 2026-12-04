# Brief C – plan steps 38, 39 and 50: a database key per laptop

Paste: `Read e2e/briefs/BRIEF_C_database_key.md and follow it. Phase 0 only: plan, change nothing.`

## Goal (checklist 38 K9, 39 K10, 50 K11)

Today every MMS database is encrypted (SQLCipher) with one fixed key written in the source code (`DB_ENCRYPTION_KEY` in `lib.rs`), which is also on GitHub. Replace it with a **random key per laptop**, kept in Windows Credential Manager (the `keyring` crate, already used for the email secret), and **re-encrypt existing databases** on the first start after the update, keeping a backup until it succeeds. Then prove it on copies of real databases.

This touches every install and every database, so this brief is **plan first**. Nothing is coded until Jess approves the plan.

## What the plan must answer

1. **Inventory:** every place the key is used (opening the app database, backups / restore, support bundle, Data Browser, tests in `tests/` and `e2e/`, `it_sql.rs`, `db_inspect.rs`, installer starting database, anything else). Never print the key; refer to it by name.
2. **Key storage:** Credential Manager entry name; per Windows account (like the email secret) or per machine; what happens when a second Windows user opens MMS on the same laptop (the database lives in that user's app data folder: confirm); what happens if the entry is deleted or the laptop is re-imaged (data becomes unreadable: recovery plan, e.g. Jess's backups / SharePoint sync).
3. **Migration (step 39):** detect an old-key database on start; copy it to a backup file; `PRAGMA rekey` (SQLCipher) to the new random key; verify it opens with the new key and the old key no longer works; delete the backup only after success; what happens if MMS is closed in the middle; how the user is told.
4. **Backups and restore:** can an older backup file or JSON export still be restored after the change? Do support bundles or exports ever include the raw database?
5. **Tests:** how the automated tests and the e2e copies keep working (for example a test-only key source), without weakening the release build.
6. **Step 50 test plan (K11):** on copies of a real laptop database and the installer's starting database, on a test Windows account: update, open, check reports / units / users are all there, confirm the old key fails. Jess does the hands-on parts.
7. **Removing the fixed key from GitHub history:** the old key stays in git history. Explain the options (it becomes useless once every database is re-keyed; rewriting history is Jess's decision and is out of scope).
8. **Risks and rollback,** effort estimate, and the order of work.

## Phases

- **Phase 0 – plan only.** Read the code, write `e2e/results/BRIEF_C_PLAN.md` answering points 1–8, list open questions for Jess. **Change no files except that plan. Stop.**
- Later phases (only after Jess approves the plan and the brief is updated): code step 38, code step 39, automated tests on copies, then step 50 with Jess.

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

Phase 0 writes `e2e/results/BRIEF_C_PLAN.md` only. Later phases write `e2e/results/BRIEF_C_SUMMARY.md` (CRLF, like the other results files) with: what was done per checklist item, Pass / Fail / Blocked / Needs Jess, evidence, proposed fixes not applied, files changed or added (for Jess to commit), and the safety confirmation (real database unchanged, no secret or key touched, no email sent by you, no tenant change).
