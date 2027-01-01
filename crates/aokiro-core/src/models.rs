use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Lifecycle state of a scheduled reminder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReminderStatus {
    Pending,
    Sent,
    Missed,
    Failed,
    Cancelled,
}

impl ReminderStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Missed => "missed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "sent" => Self::Sent,
            "missed" => Self::Missed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// Persisted meeting reminder stored in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reminder {
    pub id: String,
    pub title: String,
    pub source: String,
    pub meeting_url: Option<String>,
    pub meeting_at_utc: DateTime<Utc>,
    pub remind_at_utc: DateTime<Utc>,
    pub status: ReminderStatus,
    pub attempts: u32,
    pub next_retry_at_utc: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at_utc: DateTime<Utc>,
    pub sent_at_utc: Option<DateTime<Utc>>,
}

/// Payload for creating a new reminder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateReminderRequest {
    pub title: String,
    pub source: String,
    pub meeting_url: Option<String>,
    pub meeting_at_utc: DateTime<Utc>,
    pub remind_at_utc: DateTime<Utc>,
}

/// Single WhatsApp message item returned by `wa-bridge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhatsAppMessage {
    pub id: String,
    pub sender: String,
    pub text: String,
    pub timestamp: DateTime<Utc>,
    pub is_from_me: bool,
}

/// WhatsApp chat summary returned by `wa-bridge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhatsAppChat {
    pub jid: String,
    pub name: String,
    pub is_group: bool,
    pub is_muted: bool,
    pub is_archived: bool,
    pub unread_count: u32,
    pub last_message_at: DateTime<Utc>,
    pub messages: Vec<WhatsAppMessage>,
}

/// Response from `GET /unread` on the Go `wa-bridge` service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhatsAppUnreadResponse {
    pub connected: bool,
    pub dms: Vec<WhatsAppChat>,
    pub silent_groups: Vec<WhatsAppChat>,
    pub active_groups: Vec<WhatsAppChat>,
}

/// Detected meeting candidate from email or WhatsApp.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingCandidate {
    pub title: String,
    pub source: String,
    pub meeting_url: Option<String>,
    pub meeting_at_utc: DateTime<Utc>,
    pub snippet: String,
}

/// Summary of an important or normal inbox email.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailSummary {
    pub uid: u32,
    pub from: String,
    pub subject: String,
    pub date_utc: DateTime<Utc>,
    pub preview: String,
    pub is_unread: bool,
}

/// Spam email candidate identified for safe move to Trash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpamCandidate {
    pub uid: u32,
    pub from: String,
    pub subject: String,
    pub reason: String,
    pub score: u32,
}
