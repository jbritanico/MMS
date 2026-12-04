# Brief D – admin and tenant tasks: prepare scripts and checklists (K1–K3, K6–K8, 21.3)

Paste: `Read e2e/briefs/BRIEF_D_admin_tasks.md and follow it, one phase at a time.`

## Goal

These tasks are done by Jess or the tenant admins in Windows, Intune, Entra, Exchange and Defender. **You do not run anything that changes a tenant or a laptop's settings.** You prepare clear, reviewed instructions and PowerShell scripts, run **read-only** checks on this PC only when Jess says so, and record results she reports.

| Step | Task | What to prepare |
|---|---|---|
| **K1** | MMS users are standard Windows users, not local administrators | A read-only PowerShell check (`Get-LocalGroupMember Administrators`) Jess can run on each MMS laptop; Intune / Group Policy steps for removing users from Administrators (for IT). |
| **K2** | BitLocker and Microsoft Defender on for every MMS laptop | Read-only checks (`manage-bde -status C:` or `Get-BitLockerVolume`, `Get-MpComputerStatus`) and what "good" looks like; a one-page laptop checklist. |
| **K3** | Windows LAPS on every laptop | Intune policy steps (verify against current Microsoft documentation and cite it) and how to confirm one laptop. |
| **K6** | Tenant 2 mail flow rule: reject mail from mms@sprint-hq.com to any domain outside sprint-ae.com, sprint-iq.com, sprint-pk.com, albinalisprint-ksa.com | An Exchange Online PowerShell script for the tenant 2 admin: a **read-only "before" snapshot** (`Get-TransportRule`), the `New-TransportRule` command (rule name "MMS – allowed domains only", sender mms@sprint-hq.com, except if recipient domain is one of the four, reject with "This sender may only email Sprint domains."), a check command, and a **remove** command for rollback. Plus how to test it safely. Verify every cmdlet and parameter against current Microsoft documentation and cite the pages. |
| **K7** | Daily recipient limit for mms@sprint-hq.com | Exchange Online PowerShell for an outbound spam filter policy and rule applying only to mms@ (`New-HostedOutboundSpamFilterPolicy` / `New-HostedOutboundSpamFilterRule`), with limits above normal MMS use (propose numbers from the expected email volume: 10 workflow events per report), action "restrict the user from sending" and notify IT; before snapshot, check and rollback commands; cite Microsoft documentation. |
| **K8** | One client secret per site on the MMS Mailer app | Step-by-step portal instructions (based on checklist step 18) for each site, a table template (site, secret description, expiry, laptops) for the runbook, and the renewal process. Never handle a secret value. |
| **21.3** | Who renews the secret | A short decision note for Jess (options: Jess, Sprint IT, both with a named backup) and the reminder process (current secret expires 28 Feb 2027, reminder 29 Jan 2027). |

## Phases

- **Phase 0 – prepare.** Write everything into `e2e/admin/` (one Markdown file per task, scripts as `.ps1` with comments, every changing command clearly marked "CHANGES TENANT" or "CHANGES THIS PC"). Do **not** run any of it. Stop and show Jess the list.
- **Phase 1 – read-only checks on this PC (only if Jess says "run the K1/K2 checks").** Run the read-only K1 and K2 checks here and show the results.
- **Phase 2 – record.** As Jess or the admins report each task done, record it in `e2e/results/BRIEF_D_SUMMARY.md` (task, done by, date, evidence).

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

Write `e2e/results/BRIEF_D_SUMMARY.md` (CRLF, like the other results files) with: what was done per checklist item, Pass / Fail / Blocked / Needs Jess, evidence, proposed fixes not applied, files changed or added (for Jess to commit), and the safety confirmation (real database unchanged, no secret or key touched, no email sent by you, no tenant change).
