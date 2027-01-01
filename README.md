# Reminder (`aokiro-update`)

A local-first morning briefing, inbox cleanup, WhatsApp unread digest, and localhost meeting reminder assistant built with **Rust** and a lightweight **Go (`whatsmeow`)** WhatsApp bridge.

## What It Does

When you turn on your laptop in the morning and run `aokiro-update`, it walks through four local steps:

1. **WhatsApp Unread Digest:** Fetches unread Direct Messages (DMs), silent/muted groups, and active groups from the local `wa-bridge` service so important updates in muted groups are never missed.
2. **Email Triage & Safe Spam Cleanup:** Scans recent unread emails over IMAP, identifies spam and promotional noise, safely moves them to Trash (with confirmation or `--auto-trash`), and highlights important emails.
3. **Meeting Detection & Interactive Prompt:** Extracts upcoming meeting invites, Google Meet / Zoom / Teams links, and scheduled call times from both emails and WhatsApp messages, then asks in your terminal:
   `Is that meet important? Should I set a reminder? [y/N]`
4. **Localhost Reminder Daemon & Email Alert:** Stores approved reminders in a local SQLite database polled by `aokiro-daemon`. As long as your laptop is running, the daemon sends you an email alert via SMTP before the meeting starts.

## Architecture

- **`aokiro-update` (`crates/aokiro-cli`):** Interactive morning CLI runner.
- **`aokiro-daemon` (`crates/aokiro-daemon`):** Localhost HTTP API and background SQLite scheduler that sends SMTP reminder emails with retry backoff and missed-grace handling.
- **`aokiro-core` (`crates/aokiro-core`):** Shared `.env` configuration loader, SQLite persistence, IMAP mail triage, spam filter, and meeting extractor.
- **`wa-bridge` (`bridge/wa-bridge`):** Lightweight Go (`whatsmeow`) localhost service that maintains a local WhatsApp session and exposes unread DMs and muted/silent groups.

## Project Status

Currently building step by step:

- [x] Workspace scaffold and `.gitignore` rules
- [x] Localhost SQLite reminder daemon and SMTP email alerts
- [x] IMAP inbox scan, spam-to-trash cleanup, and meeting detection
- [ ] `aokiro-update` interactive morning workflow
- [ ] Go `whatsmeow` WhatsApp bridge (DMs and silent groups)
- [ ] One-command installer (`install.sh`) and release workflow

## Localhost Daemon API (`aokiro-daemon`)

`aokiro-daemon` listens on `127.0.0.1:8766` by default (`GHOST_HOST` / `GHOST_PORT`) and polls SQLite (`GHOST_DATABASE_URL`) every `GHOST_SCHEDULER_POLL_MS` milliseconds:

- `GET /health` returns daemon status, pending reminder count, and SMTP readiness
- `GET /reminders?all=true` lists pending or all reminders
- `POST /reminders` schedules a reminder with deduplication by `(title, meeting_at_utc)`
- `DELETE /reminders/{id}` cancels a pending reminder by ID or prefix
- `POST /reminders/test-email` verifies SMTP delivery immediately
