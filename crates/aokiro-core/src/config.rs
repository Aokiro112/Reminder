use anyhow::{Context, Result};
use chrono_tz::Tz;
use std::env;
use std::path::PathBuf;

/// Runtime configuration loaded from `.env` and environment variables.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub daemon_host: String,
    pub daemon_port: u16,
    pub daemon_url: String,
    pub database_path: PathBuf,
    pub timezone: Tz,

    pub wa_bridge_url: String,

    pub imap_host: String,
    pub imap_port: u16,
    pub imap_username: String,
    pub imap_password: String,
    pub imap_trash_folder: String,
    pub mail_scan_limit: usize,
    pub auto_trash_spam: bool,
    pub vip_senders: Vec<String>,

    pub reminder_lead_mins: i64,

    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: String,
    pub smtp_username: String,
    pub smtp_password: String,
    pub email_from: String,
    pub email_to: String,

    pub scheduler_poll_ms: u64,
    pub email_max_attempts: u32,
    pub email_retry_base_secs: u64,
    pub missed_grace_secs: i64,
}

impl AppConfig {
    /// Loads configuration from local `.env` or `~/.config/aokiro-reminder/.env`.
    pub fn load() -> Result<Self> {
        if dotenvy::dotenv().is_err() {
            if let Some(home) = home_dir() {
                let fallback = home.join(".config/aokiro-reminder/.env");
                if fallback.exists() {
                    let _ = dotenvy::from_path(fallback);
                }
            }
        }

        let daemon_host = env_or("GHOST_HOST", "127.0.0.1");
        let daemon_port: u16 = env_or("GHOST_PORT", "8766")
            .parse()
            .context("invalid GHOST_PORT")?;
        let daemon_url = env_or(
            "GHOST_BRIDGE_URL",
            &format!("http://{}:{}", daemon_host, daemon_port),
        );

        let default_db = home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local/share/ghost/ghost.db");
        let raw_db = env_or("GHOST_DATABASE_URL", &default_db.to_string_lossy());
        let database_path = PathBuf::from(raw_db.strip_prefix("sqlite://").unwrap_or(&raw_db));

        let tz_name = env_or("GHOST_TIMEZONE", "Asia/Kolkata");
        let timezone: Tz = tz_name
            .parse()
            .with_context(|| format!("invalid GHOST_TIMEZONE: {}", tz_name))?;

        let wa_bridge_url = env_or("AOKIRO_WA_BRIDGE_URL", "http://127.0.0.1:8767");

        let smtp_host = env_or("GHOST_SMTP_HOST", "smtp.gmail.com");
        let smtp_port: u16 = env_or("GHOST_SMTP_PORT", "587")
            .parse()
            .context("invalid GHOST_SMTP_PORT")?;
        let smtp_tls = env_or("GHOST_SMTP_TLS", "starttls").to_lowercase();
        let smtp_username = env_or("GHOST_SMTP_USERNAME", "");
        let mut smtp_password = env_or("GHOST_SMTP_PASSWORD", "");
        if smtp_host.to_lowercase().contains("gmail") {
            smtp_password = smtp_password.split_whitespace().collect();
        }

        let imap_host = env_or("AOKIRO_IMAP_HOST", "imap.gmail.com");
        let imap_port: u16 = env_or("AOKIRO_IMAP_PORT", "993")
            .parse()
            .context("invalid AOKIRO_IMAP_PORT")?;
        let imap_username = env_non_empty("AOKIRO_IMAP_USERNAME").unwrap_or_else(|| smtp_username.clone());
        let mut imap_password = env_non_empty("AOKIRO_IMAP_PASSWORD").unwrap_or_else(|| smtp_password.clone());
        if imap_host.to_lowercase().contains("gmail") {
            imap_password = imap_password.split_whitespace().collect();
        }
        let imap_trash_folder = env_or("AOKIRO_IMAP_TRASH_FOLDER", "[Gmail]/Trash");
        let mail_scan_limit: usize = env_or("AOKIRO_MAIL_SCAN_LIMIT", "35")
            .parse()
            .context("invalid AOKIRO_MAIL_SCAN_LIMIT")?;
        let auto_trash_spam = env_bool("AOKIRO_AUTO_TRASH_SPAM", false);
        let vip_senders = env_or("AOKIRO_VIP_SENDERS", "")
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let reminder_lead_mins: i64 = env_or("AOKIRO_REMINDER_LEAD_MINS", "15")
            .parse()
            .context("invalid AOKIRO_REMINDER_LEAD_MINS")?;

        let email_from = env_non_empty("GHOST_EMAIL_FROM").unwrap_or_else(|| smtp_username.clone());
        let email_to = env_non_empty("GHOST_EMAIL_TO").unwrap_or_else(|| email_from.clone());

        let scheduler_poll_ms: u64 = env_or("GHOST_SCHEDULER_POLL_MS", "1000")
            .parse()
            .context("invalid GHOST_SCHEDULER_POLL_MS")?;
        let email_max_attempts: u32 = env_or("GHOST_EMAIL_MAX_ATTEMPTS", "5")
            .parse()
            .context("invalid GHOST_EMAIL_MAX_ATTEMPTS")?;
        let email_retry_base_secs: u64 = env_or("GHOST_EMAIL_RETRY_BASE_SECS", "5")
            .parse()
            .context("invalid GHOST_EMAIL_RETRY_BASE_SECS")?;
        let missed_grace_secs: i64 = env_or("GHOST_MISSED_GRACE_SECS", "900")
            .parse()
            .context("invalid GHOST_MISSED_GRACE_SECS")?;

        Ok(Self {
            daemon_host,
            daemon_port,
            daemon_url,
            database_path,
            timezone,
            wa_bridge_url,
            imap_host,
            imap_port,
            imap_username,
            imap_password,
            imap_trash_folder,
            mail_scan_limit,
            auto_trash_spam,
            vip_senders,
            reminder_lead_mins,
            smtp_host,
            smtp_port,
            smtp_tls,
            smtp_username,
            smtp_password,
            email_from,
            email_to,
            scheduler_poll_ms,
            email_max_attempts,
            email_retry_base_secs,
            missed_grace_secs,
        })
    }

    /// Returns true if SMTP credentials and addresses are populated.
    pub fn has_smtp_config(&self) -> bool {
        !self.smtp_username.is_empty()
            && !self.smtp_password.is_empty()
            && !self.email_from.is_empty()
            && !self.email_to.is_empty()
    }

    /// Returns true if IMAP credentials are populated.
    pub fn has_imap_config(&self) -> bool {
        !self.imap_username.is_empty() && !self.imap_password.is_empty()
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

fn env_or(key: &str, default: &str) -> String {
    env_non_empty(key).unwrap_or_else(|| default.to_string())
}

fn env_non_empty(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|v| {
        let trimmed = v.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}

fn env_bool(key: &str, default: bool) -> bool {
    match env::var(key) {
        Ok(v) => matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Err(_) => default,
    }
}
