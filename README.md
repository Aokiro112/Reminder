# Reminder (`aokiro-update`)

A local-first morning briefing, inbox spam cleaner, WhatsApp unread digest, and localhost meeting reminder assistant built with **Rust** and a lightweight **Go (`whatsmeow`)** WhatsApp bridge.

Turn on your laptop in the morning, open a terminal, type `aokiro-update`, and review everything in one pass without cloud trackers or external SaaS dependencies.

---

## Table of Contents

1. [Morning Workflow](#morning-workflow)
2. [Architecture](#architecture)
3. [One-Command Installation](#one-command-installation)
4. [First-Time Setup (Email & WhatsApp)](#first-time-setup-email--whatsapp)
5. [CLI Usage & Commands](#cli-usage--commands)
6. [Configuration Reference (`.env`)](#configuration-reference-env)
7. [Localhost Services & APIs](#localhost-services--apis)
8. [Safety & Privacy Guarantees](#safety--privacy-guarantees)
9. [Building From Source](#building-from-source)
10. [Troubleshooting](#troubleshooting)

---

## Morning Workflow

When you run `aokiro-update`, it executes four steps locally:

1. **WhatsApp Unread Digest (`wa-bridge`):**
   Fetches unread conversations grouped into:
   - **Unread DMs**
   - **Silent / Muted Groups** (so important updates inside muted or archived groups are surfaced cleanly)
   - **Active Groups**
2. **Email Triage & Safe Spam Cleanup (`aokiro-core::mail`):**
   - Connects over TLS IMAP to your inbox (`UNSEEN` messages up to `AOKIRO_MAIL_SCAN_LIMIT`).
   - Scores promotional and scam emails while protecting VIP senders and meeting invitations.
   - Moves confirmed spam safely to **Trash** (`[Gmail]/Trash`), either after `[y/N]` confirmation or automatically with `--auto-trash`.
   - Prints important unread emails with sender, subject, timestamp, and preview.
3. **Meeting Detection & Interactive Confirmation (`aokiro-core::meeting`):**
   - Extracts meetings from `.ics` calendar attachments, Google Meet / Zoom / Teams links, and natural date/time mentions across both Email and WhatsApp (including `"today"`, `"tomorrow"`, `"aaj"`, `"kal"`, ISO dates, and clock times).
   - Prompts interactively in the terminal:
     `Is that meet important? Should I set a reminder? [y/N]:`
   - Answering `y` or `yes` schedules a reminder in local SQLite (`remind_at = meeting_time - lead_mins`).
4. **Localhost Reminder Daemon & Email Alert (`aokiro-daemon`):**
   - Runs quietly on `localhost` while your laptop is on.
   - Polls SQLite and sends a formatted reminder email via SMTP (plus a Linux `notify-send` desktop alert when available) with retry backoff and missed-grace handling.

---

## Architecture

```text
Terminal: `aokiro-update` (Rust CLI: crates/aokiro-cli)
   ├──> GET http://127.0.0.1:8767/unread      (Go wa-bridge: bridge/wa-bridge)
   │      └── Unread DMs, Muted/Silent Groups, Active Groups (whatsmeow + SQLite)
   ├──> TLS IMAP 993                          (Rust: crates/aokiro-core/src/mail.rs)
   │      └── Unread scan, VIP-safe spam scoring, UID MOVE to Trash, .ics parsing
   └──> POST http://127.0.0.1:8766/reminders  (Rust Daemon: crates/aokiro-daemon)
          └── SQLite WAL store + Scheduler loop + Lettre SMTP email delivery
```

### Repository Layout

- `crates/aokiro-core`: Configuration loader, SQLite `ReminderStore`, IMAP scanner, spam classifier, and meeting extractor.
- `crates/aokiro-daemon`: Localhost Axum HTTP API (`127.0.0.1:8766`) and background reminder scheduler with SMTP delivery.
- `crates/aokiro-cli`: `aokiro-update` binary for interactive morning runs and reminder/daemon subcommands.
- `bridge/wa-bridge`: Zero-CGO Go service using `go.mau.fi/whatsmeow` and `modernc.org/sqlite` listening on `127.0.0.1:8767`.
- `install.sh`: One-command installer for Linux and macOS.
- `.github/workflows/`: CI test workflow and tagged binary release workflow.

---

## One-Command Installation

Run this single command in your terminal:

```bash
curl -fsSL https://raw.githubusercontent.com/Aokiro112/Reminder/main/install.sh | bash
```

What `install.sh` does:
1. Detects your OS and CPU architecture (`linux-x86_64`, `macos-arm64`, etc.).
2. Downloads prebuilt `aokiro-update`, `aokiro-daemon`, and `wa-bridge` binaries from the latest GitHub Release if available, or automatically builds from source if `cargo` and `go` are installed.
3. Installs all binaries into `~/.local/bin` (override with `AOKIRO_INSTALL_DIR`).
4. Creates `~/.config/aokiro-reminder/.env` from `.env.example` if no config exists yet.
5. On Linux with `systemd --user`, installs `aokiro-daemon.service` and `aokiro-wa-bridge.service`.

Make sure `~/.local/bin` is in your `PATH`:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

To force a source build directly from a cloned repo:

```bash
./install.sh --from-source
```

---

## First-Time Setup (Email & WhatsApp)

### 1. Configure Email (Gmail IMAP + SMTP)

1. Enable **2-Step Verification** on your Google Account.
2. Create a 16-character **App Password** at `https://myaccount.google.com/apppasswords`.
3. Add your credentials to `.env` (either in the project folder or in `~/.config/aokiro-reminder/.env`):

```env
GHOST_SMTP_HOST=smtp.gmail.com
GHOST_SMTP_PORT=587
GHOST_SMTP_TLS=starttls
GHOST_SMTP_USERNAME=you@gmail.com
GHOST_SMTP_PASSWORD=your_16_char_app_password
GHOST_EMAIL_FROM=you@gmail.com
GHOST_EMAIL_TO=you@gmail.com
```

By default, `AOKIRO_IMAP_USERNAME` and `AOKIRO_IMAP_PASSWORD` fall back to `GHOST_SMTP_USERNAME` and `GHOST_SMTP_PASSWORD`, so one App Password powers both inbox scanning and reminder delivery.

### 2. Pair WhatsApp (`wa-bridge`)

Run `wa-bridge` in a terminal for the initial QR scan:

```bash
wa-bridge
```

Scan the printed QR code from **WhatsApp -> Linked Devices -> Link a Device**. Your session is saved locally in `~/.local/share/ghost/wa-session.db`.

### 3. Enable Background Localhost Services (Linux)

```bash
systemctl --user enable --now aokiro-daemon aokiro-wa-bridge
```

Verify both services are healthy:

```bash
aokiro-update daemon status
aokiro-update daemon test-email
```

---

## CLI Usage & Commands

### Morning Briefing

```bash
aokiro-update
```

Available flags for `aokiro-update`:

| Flag | Description |
| :--- | :--- |
| `--dry-run` | Preview detected spam and meetings without moving emails or saving reminders |
| `--auto-trash` | Move detected spam emails to Trash without prompting `[y/N]` |
| `--skip-wa` | Skip fetching WhatsApp unread conversations |
| `--skip-mail` | Skip IMAP inbox scan and spam cleanup |
| `--lead-mins <N>` | Override how many minutes before a meeting the reminder email fires |

### Reminder Management

```bash
# List pending reminders
aokiro-update reminders list

# List all reminders (pending, sent, missed, failed, cancelled)
aokiro-update reminders list --all

# Manually add a reminder in your configured local timezone
aokiro-update reminders add --title "Design Review" --at "2027-01-02 16:30" --url "https://meet.google.com/abc-defg-hij" --lead-mins 15

# Cancel a pending reminder by ID or short prefix
aokiro-update reminders cancel 3f9a1c2b
```

### Daemon Utilities

```bash
aokiro-update daemon status
aokiro-update daemon test-email
```

---

## Configuration Reference (`.env`)

`aokiro-update`, `aokiro-daemon`, and `wa-bridge` read `.env` from the current working directory first, then fall back to `~/.config/aokiro-reminder/.env`.

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `GHOST_HOST` | `127.0.0.1` | Bind host for `aokiro-daemon` |
| `GHOST_PORT` | `8766` | Bind port for `aokiro-daemon` |
| `GHOST_BRIDGE_URL` | `http://127.0.0.1:8766` | Daemon URL used by `aokiro-update` |
| `GHOST_DATABASE_URL` | `sqlite://$HOME/.local/share/ghost/ghost.db` | SQLite file path for reminders |
| `GHOST_TIMEZONE` | `Asia/Kolkata` | IANA timezone for parsing and formatting times |
| `AOKIRO_WA_BRIDGE_URL` | `http://127.0.0.1:8767` | URL of `wa-bridge` |
| `AOKIRO_WA_BRIDGE_HOST` | `127.0.0.1` | Bind host for `wa-bridge` |
| `AOKIRO_WA_BRIDGE_PORT` | `8767` | Bind port for `wa-bridge` |
| `AOKIRO_WA_DB_PATH` | `$HOME/.local/share/ghost/wa-session.db` | WhatsApp SQLite session path |
| `AOKIRO_IMAP_HOST` | `imap.gmail.com` | IMAP server host |
| `AOKIRO_IMAP_PORT` | `993` | IMAP TLS port |
| `AOKIRO_IMAP_USERNAME` | `GHOST_SMTP_USERNAME` | IMAP login email |
| `AOKIRO_IMAP_PASSWORD` | `GHOST_SMTP_PASSWORD` | IMAP App Password |
| `AOKIRO_IMAP_TRASH_FOLDER` | `[Gmail]/Trash` | Target folder when trashing spam |
| `AOKIRO_MAIL_SCAN_LIMIT` | `35` | Maximum unread emails fetched per run |
| `AOKIRO_AUTO_TRASH_SPAM` | `false` | Automatically trash spam without prompting |
| `AOKIRO_VIP_SENDERS` | empty | Comma-separated emails/domains never marked as spam |
| `AOKIRO_REMINDER_LEAD_MINS` | `15` | Default reminder lead time before a meeting |
| `GHOST_SMTP_HOST` | `smtp.gmail.com` | Outgoing SMTP host |
| `GHOST_SMTP_PORT` | `587` | Outgoing SMTP port |
| `GHOST_SMTP_TLS` | `starttls` | `starttls` (587) or `tls` (465) |
| `GHOST_SMTP_USERNAME` | empty | SMTP username |
| `GHOST_SMTP_PASSWORD` | empty | SMTP password or App Password |
| `GHOST_EMAIL_FROM` | `GHOST_SMTP_USERNAME` | Sender email address |
| `GHOST_EMAIL_TO` | `GHOST_EMAIL_FROM` | Destination email for reminders |
| `GHOST_SCHEDULER_POLL_MS` | `1000` | Scheduler polling interval in ms |
| `GHOST_EMAIL_MAX_ATTEMPTS` | `5` | Max SMTP retries before marking `failed` |
| `GHOST_EMAIL_RETRY_BASE_SECS` | `5` | Base seconds for exponential retry backoff |
| `GHOST_MISSED_GRACE_SECS` | `900` | Grace window after meeting time before marking `missed` |

---

## Localhost Services & APIs

### `aokiro-daemon` (`http://127.0.0.1:8766`)

- `GET /health` returns `{ "status": "ok", "pending_count": N, "smtp_configured": true }`
- `GET /reminders?all=true` returns pending (or all) reminders sorted by `remind_at_utc`
- `POST /reminders` creates a reminder and deduplicates identical `(title, meeting_at_utc)` pairs
- `DELETE /reminders/{id}` cancels a pending reminder by full UUID or prefix
- `POST /reminders/test-email` triggers an immediate test email

### `wa-bridge` (`http://127.0.0.1:8767`)

- `GET /health` returns `{ "status": "ok", "logged_in": true, "connected": true }`
- `GET /unread` returns unread `dms`, `silent_groups`, and `active_groups` with recent messages
- `POST /clear-unread` resets local unread counters in `wa-inbox.db`

---

## Safety & Privacy Guarantees

- **Localhost only:** Both `aokiro-daemon` and `wa-bridge` bind to `127.0.0.1` by default.
- **No permanent email deletion:** Spam cleanup uses IMAP `UID MOVE` (or `COPY` + `\Deleted` fallback) into `[Gmail]/Trash`.
- **VIP & Meeting protection:** Senders matching `AOKIRO_VIP_SENDERS` and emails containing calendar invites or Meet/Zoom/Teams links are never classified as spam.
- **Read-only WhatsApp fetching:** `wa-bridge` only reads incoming events and history syncs; it never sends automated replies.
- **Secrets stay local:** `.env`, SQLite `*.db` files, and `wa-session*` are excluded by `.gitignore`.

---

## Building From Source

```bash
# Run Rust unit tests
cargo test --workspace

# Build Rust binaries
cargo build --release

# Run Go bridge tests and build binary
cd bridge/wa-bridge
go test -v ./...
go build -o ../../target/release/wa-bridge .
```

---

## Troubleshooting

- **`WhatsApp bridge unavailable at http://127.0.0.1:8767`:**
  Start `wa-bridge` manually or via `systemctl --user start aokiro-wa-bridge`. On first run, scan the QR code in the terminal.
- **`IMAP login failed`:**
  Confirm IMAP is enabled in Gmail settings and that you are using a 16-character Google App Password instead of your normal account password.
- **`aokiro-daemon` offline during `aokiro-update`:**
  `aokiro-update` automatically tries to launch a sibling `aokiro-daemon` process and still saves reminders directly to SQLite. Ensure `aokiro-daemon` is running (`systemctl --user status aokiro-daemon`) so due reminders send emails.
- **Spam moved unexpectedly or missed:**
  Test with `aokiro-update --dry-run` first and add important contacts or domains to `AOKIRO_VIP_SENDERS`.
