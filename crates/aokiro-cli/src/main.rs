//! `aokiro-update` morning briefing, mail triage, WhatsApp digest, and interactive reminder CLI.

use aokiro_core::config::AppConfig;
use aokiro_core::db::ReminderStore;
use aokiro_core::mail::{move_uids_to_trash, scan_inbox};
use aokiro_core::meeting::{deduplicate_meetings, extract_meetings_from_text};
use aokiro_core::models::{
    CreateReminderRequest, MeetingCandidate, Reminder, WhatsAppChat, WhatsAppUnreadResponse,
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use clap::{Args, Parser, Subcommand};
use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};
use std::time::Duration as StdDuration;

#[derive(Debug, Parser)]
#[command(
    name = "aokiro-update",
    version,
    about = "Morning briefing, WhatsApp unread digest, mail spam cleanup, and localhost meeting reminders"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[command(flatten)]
    run_opts: MorningRunOpts,
}

#[derive(Debug, Args, Default, Clone)]
struct MorningRunOpts {
    /// Preview detected spam and meetings without moving mail or saving reminders.
    #[arg(long)]
    dry_run: bool,

    /// Automatically move detected spam emails to Trash without asking.
    #[arg(long)]
    auto_trash: bool,

    /// Skip fetching WhatsApp unread conversations.
    #[arg(long)]
    skip_wa: bool,

    /// Skip IMAP email scan and spam cleanup.
    #[arg(long)]
    skip_mail: bool,

    /// Minutes before a meeting to send the reminder email.
    #[arg(long)]
    lead_mins: Option<i64>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Manage scheduled localhost reminders.
    Reminders {
        #[command(subcommand)]
        action: ReminderCmd,
    },
    /// Check or test the localhost reminder daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
}

#[derive(Debug, Subcommand)]
enum ReminderCmd {
    /// List pending (or all) scheduled reminders.
    List {
        #[arg(long)]
        all: bool,
    },
    /// Manually schedule a reminder using local time (YYYY-MM-DD HH:MM).
    Add {
        #[arg(long)]
        title: String,
        #[arg(long)]
        at: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        lead_mins: Option<i64>,
    },
    /// Cancel a pending reminder by ID or prefix.
    Cancel { id: String },
}

#[derive(Debug, Subcommand)]
enum DaemonCmd {
    /// Check whether aokiro-daemon is healthy on localhost.
    Status,
    /// Send a test reminder email via the running daemon.
    TestEmail,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = AppConfig::load()?;
    let http = reqwest::Client::builder()
        .timeout(StdDuration::from_secs(10))
        .build()?;

    match cli.command {
        None => run_morning_briefing(&cfg, &http, &cli.run_opts).await,
        Some(Commands::Reminders { action }) => handle_reminders(&cfg, &http, action).await,
        Some(Commands::Daemon { action }) => handle_daemon(&cfg, &http, action).await,
    }
}

async fn run_morning_briefing(
    cfg: &AppConfig,
    http: &reqwest::Client,
    opts: &MorningRunOpts,
) -> Result<()> {
    println!("=== aokiro-update Morning Briefing ===");
    let daemon_online = ensure_daemon_running(cfg, http).await;
    if daemon_online {
        println!("[daemon] Online at {}", cfg.daemon_url);
    } else {
        println!(
            "[daemon] Offline (saving reminders directly to SQLite at {}; start `aokiro-daemon` to send emails)",
            cfg.database_path.display()
        );
    }

    let mut all_meetings: Vec<MeetingCandidate> = Vec::new();

    if !opts.skip_wa {
        println!("\n--- 1. WhatsApp Unread Digest ---");
        match fetch_whatsapp_unread(cfg, http).await {
            Ok(wa) => {
                if !wa.connected {
                    println!("WhatsApp bridge is running, but not logged in yet. Run `wa-bridge` in a terminal to scan the QR code.");
                } else {
                    print_wa_section("Unread DMs", &wa.dms, cfg.timezone);
                    print_wa_section("Silent / Muted Groups", &wa.silent_groups, cfg.timezone);
                    print_wa_section("Active Groups", &wa.active_groups, cfg.timezone);

                    for chat in wa
                        .dms
                        .iter()
                        .chain(wa.silent_groups.iter())
                        .chain(wa.active_groups.iter())
                    {
                        for msg in &chat.messages {
                            let label = if chat.is_group {
                                format!("whatsapp:{} ({})", chat.name, msg.sender)
                            } else {
                                format!("whatsapp:{}", chat.name)
                            };
                            let mut found = extract_meetings_from_text(
                                &label,
                                &chat.name,
                                &msg.text,
                                msg.timestamp,
                                cfg.timezone,
                            );
                            all_meetings.append(&mut found);
                        }
                    }
                }
            }
            Err(err) => {
                println!("WhatsApp bridge unavailable at {}: {}", cfg.wa_bridge_url, err);
                println!("Tip: start `wa-bridge` so DMs and silent groups appear here.");
            }
        }
    }

    if !opts.skip_mail {
        println!("\n--- 2. Email Check & Spam Cleanup ---");
        if !cfg.has_imap_config() {
            println!("IMAP credentials not set in .env (skipping mail scan).");
        } else {
            match scan_inbox(cfg).await {
                Ok(scan) => {
                    println!("Scanned {} unread email(s).", scan.total_scanned);

                    if scan.spam_candidates.is_empty() {
                        println!("Spam: none detected.");
                    } else {
                        println!("\nDetected {} spam/promotional email(s):", scan.spam_candidates.len());
                        for spam in &scan.spam_candidates {
                            println!("  - [UID {}] {} | {} ({})", spam.uid, spam.from, spam.subject, spam.reason);
                        }
                        if opts.dry_run {
                            println!("Dry run enabled: leaving spam in INBOX.");
                        } else {
                            let should_trash = opts.auto_trash
                                || cfg.auto_trash_spam
                                || prompt_yes_no("Move these spam emails to Trash? [y/N]: ")?;
                            if should_trash {
                                let uids: Vec<u32> = scan.spam_candidates.iter().map(|s| s.uid).collect();
                                let moved = move_uids_to_trash(cfg, &uids).await?;
                                println!("Moved {} spam email(s) to {}.", moved, cfg.imap_trash_folder);
                            } else {
                                println!("Skipped moving spam emails.");
                            }
                        }
                    }

                    if scan.important_mails.is_empty() {
                        println!("\nImportant unread mails: none.");
                    } else {
                        println!("\nImportant unread mail(s) ({}):", scan.important_mails.len());
                        for mail in scan.important_mails.iter().take(12) {
                            let local_t = mail.date_utc.with_timezone(&cfg.timezone);
                            println!(
                                "  * [{}] {} | {}\n    {}",
                                local_t.format("%d %b %I:%M %p"),
                                mail.from,
                                mail.subject,
                                mail.preview
                            );
                        }
                    }

                    all_meetings.extend(scan.meetings);
                }
                Err(err) => {
                    println!("Mail scan failed: {}", err);
                }
            }
        }
    }

    println!("\n--- 3. Meetings & Reminders ---");
    let cutoff = Utc::now() - Duration::hours(2);
    let meetings: Vec<MeetingCandidate> = deduplicate_meetings(all_meetings)
        .into_iter()
        .filter(|m| m.meeting_at_utc >= cutoff)
        .collect();
    if meetings.is_empty() {
        println!("No upcoming meetings detected in unread messages or emails.");
    } else {
        let lead_mins = opts.lead_mins.unwrap_or(cfg.reminder_lead_mins);
        println!("Found {} meeting candidate(s):", meetings.len());
        for (idx, meet) in meetings.iter().enumerate() {
            let local_t = meet.meeting_at_utc.with_timezone(&cfg.timezone);
            println!("\n[{}/{}] {}", idx + 1, meetings.len(), meet.title);
            println!("  Source : {}", meet.source);
            println!("  Time   : {}", local_t.format("%Y-%m-%d %I:%M %p %Z"));
            if let Some(url) = &meet.meeting_url {
                println!("  Link   : {}", url);
            }
            if !meet.snippet.is_empty() {
                println!("  Note   : {}", meet.snippet);
            }

            if opts.dry_run {
                println!("  Dry run: skipping reminder prompt.");
                continue;
            }

            if prompt_yes_no("Is that meet important? Should I set a reminder? [y/N]: ")? {
                let remind_at = compute_remind_at(meet.meeting_at_utc, lead_mins, Utc::now());
                let req = CreateReminderRequest {
                    title: meet.title.clone(),
                    source: meet.source.clone(),
                    meeting_url: meet.meeting_url.clone(),
                    meeting_at_utc: meet.meeting_at_utc,
                    remind_at_utc: remind_at,
                };
                let saved = save_reminder(cfg, http, daemon_online, req).await?;
                let remind_local = saved.remind_at_utc.with_timezone(&cfg.timezone);
                println!(
                    "  -> Reminder set! Email alert scheduled for {} (id: {}).",
                    remind_local.format("%Y-%m-%d %I:%M %p %Z"),
                    &saved.id[..8.min(saved.id.len())]
                );
            }
        }
    }

    println!("\nMorning briefing complete.");
    Ok(())
}

async fn handle_reminders(
    cfg: &AppConfig,
    http: &reqwest::Client,
    action: ReminderCmd,
) -> Result<()> {
    let daemon_online = is_daemon_healthy(cfg, http).await;
    match action {
        ReminderCmd::List { all } => {
            let items: Vec<Reminder> = if daemon_online {
                http.get(format!("{}/reminders?all={}", cfg.daemon_url, all))
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?
            } else {
                let store = ReminderStore::open(&cfg.database_path)?;
                store.list_reminders(all)?
            };

            if items.is_empty() {
                println!("No reminders found.");
            } else {
                for r in items {
                    let local_meet = r.meeting_at_utc.with_timezone(&cfg.timezone);
                    let local_remind = r.remind_at_utc.with_timezone(&cfg.timezone);
                    println!(
                        "{} | {:?} | {} | meet: {} | alert: {}",
                        &r.id[..8.min(r.id.len())],
                        r.status,
                        r.title,
                        local_meet.format("%Y-%m-%d %I:%M %p"),
                        local_remind.format("%Y-%m-%d %I:%M %p")
                    );
                }
            }
        }
        ReminderCmd::Add {
            title,
            at,
            url,
            lead_mins,
        } => {
            let meeting_at_utc = parse_local_input(&at, cfg.timezone)?;
            let lead = lead_mins.unwrap_or(cfg.reminder_lead_mins);
            let remind_at_utc = compute_remind_at(meeting_at_utc, lead, Utc::now());
            let saved = save_reminder(
                cfg,
                http,
                daemon_online,
                CreateReminderRequest {
                    title,
                    source: "manual".to_string(),
                    meeting_url: url,
                    meeting_at_utc,
                    remind_at_utc,
                },
            )
            .await?;
            println!(
                "Reminder scheduled (id: {}) for {}",
                &saved.id[..8.min(saved.id.len())],
                saved
                    .remind_at_utc
                    .with_timezone(&cfg.timezone)
                    .format("%Y-%m-%d %I:%M %p %Z")
            );
        }
        ReminderCmd::Cancel { id } => {
            let cancelled = if daemon_online {
                let resp = http
                    .delete(format!("{}/reminders/{}", cfg.daemon_url, id))
                    .send()
                    .await?;
                resp.status().is_success()
            } else {
                let store = ReminderStore::open(&cfg.database_path)?;
                store.cancel_reminder(&id)?
            };
            if cancelled {
                println!("Cancelled reminder {}.", id);
            } else {
                println!("No matching pending reminder found for {}.", id);
            }
        }
    }
    Ok(())
}

async fn handle_daemon(cfg: &AppConfig, http: &reqwest::Client, action: DaemonCmd) -> Result<()> {
    match action {
        DaemonCmd::Status => {
            let resp = http
                .get(format!("{}/health", cfg.daemon_url))
                .send()
                .await
                .with_context(|| format!("aokiro-daemon is not reachable at {}", cfg.daemon_url))?;
            let body: serde_json::Value = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        DaemonCmd::TestEmail => {
            let resp = http
                .post(format!("{}/reminders/test-email", cfg.daemon_url))
                .send()
                .await
                .with_context(|| format!("aokiro-daemon is not reachable at {}", cfg.daemon_url))?;
            if resp.status().is_success() {
                println!("Test email sent successfully to {}.", cfg.email_to);
            } else {
                let text = resp.text().await.unwrap_or_default();
                bail!("test email failed: {}", text);
            }
        }
    }
    Ok(())
}

async fn fetch_whatsapp_unread(
    cfg: &AppConfig,
    http: &reqwest::Client,
) -> Result<WhatsAppUnreadResponse> {
    let resp = http
        .get(format!("{}/unread", cfg.wa_bridge_url))
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.json().await?)
}

fn print_wa_section(title: &str, chats: &[WhatsAppChat], tz: Tz) {
    println!("\n{} ({}):", title, chats.len());
    if chats.is_empty() {
        println!("  (none)");
        return;
    }
    for chat in chats {
        let flags = match (chat.is_muted, chat.is_archived) {
            (true, true) => " [muted, archived]",
            (true, false) => " [muted]",
            (false, true) => " [archived]",
            (false, false) => "",
        };
        println!("  * {}{} ({} unread)", chat.name, flags, chat.unread_count);
        for msg in chat.messages.iter().rev().take(4).rev() {
            let t = msg.timestamp.with_timezone(&tz);
            println!("      [{}] {}: {}", t.format("%I:%M %p"), msg.sender, msg.text);
        }
    }
}

async fn ensure_daemon_running(cfg: &AppConfig, http: &reqwest::Client) -> bool {
    if is_daemon_healthy(cfg, http).await {
        return true;
    }

    // Prefer systemd user unit if installed so it does not race for port 8766.
    if let Ok(status) = Command::new("systemctl")
        .args(["--user", "start", "aokiro-daemon"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        if status.success() {
            for _ in 0..10 {
                tokio::time::sleep(StdDuration::from_millis(200)).await;
                if is_daemon_healthy(cfg, http).await {
                    return true;
                }
            }
        }
    }

    let daemon_bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("aokiro-daemon")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| "aokiro-daemon".into());

    let spawned = Command::new(daemon_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    if spawned.is_ok() {
        for _ in 0..8 {
            tokio::time::sleep(StdDuration::from_millis(250)).await;
            if is_daemon_healthy(cfg, http).await {
                return true;
            }
        }
    }
    false
}

async fn is_daemon_healthy(cfg: &AppConfig, http: &reqwest::Client) -> bool {
    http.get(format!("{}/health", cfg.daemon_url))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

async fn save_reminder(
    cfg: &AppConfig,
    http: &reqwest::Client,
    daemon_online: bool,
    req: CreateReminderRequest,
) -> Result<Reminder> {
    if daemon_online {
        let resp = http
            .post(format!("{}/reminders", cfg.daemon_url))
            .json(&req)
            .send()
            .await?
            .error_for_status()?;
        return Ok(resp.json().await?);
    }
    let store = ReminderStore::open(&cfg.database_path)?;
    store.create_reminder(req)
}

fn prompt_yes_no(prompt: &str) -> Result<bool> {
    print!("{}", prompt);
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(parse_yes_answer(&line))
}

fn parse_yes_answer(input: &str) -> bool {
    matches!(input.trim().to_lowercase().as_str(), "y" | "yes" | "haan" | "ha")
}

fn compute_remind_at(
    meeting_at_utc: DateTime<Utc>,
    lead_mins: i64,
    now_utc: DateTime<Utc>,
) -> DateTime<Utc> {
    let target = meeting_at_utc - Duration::minutes(lead_mins.max(0));
    let min_future = now_utc + Duration::seconds(10);
    if target < min_future {
        min_future
    } else {
        target
    }
}

fn parse_local_input(raw: &str, tz: Tz) -> Result<DateTime<Utc>> {
    let naive = NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M")
        .with_context(|| format!("expected 'YYYY-MM-DD HH:MM', got '{}'", raw))?;
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Ok(dt.with_timezone(&Utc)),
        LocalResult::None => Err(anyhow!("invalid local datetime in {}", tz)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yes_answers_and_clamps_near_reminders() {
        assert!(parse_yes_answer("yes"));
        assert!(parse_yes_answer("Y\n"));
        assert!(parse_yes_answer("haan"));
        assert!(!parse_yes_answer("no"));
        assert!(!parse_yes_answer(""));

        let now = Utc::now();
        let soon_meeting = now + Duration::minutes(5);
        let remind = compute_remind_at(soon_meeting, 15, now);
        assert!(remind >= now + Duration::seconds(9));
    }
}
