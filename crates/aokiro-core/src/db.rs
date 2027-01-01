use crate::models::{CreateReminderRequest, Reminder, ReminderStatus};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Thread-safe SQLite repository for reminders.
#[derive(Clone)]
pub struct ReminderStore {
    conn: Arc<Mutex<Connection>>,
}

impl ReminderStore {
    /// Opens or creates the SQLite database at `path` and applies schema migrations.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db dir: {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open sqlite db: {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    /// Creates an in-memory SQLite store for unit tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS reminders (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                source TEXT NOT NULL,
                meeting_url TEXT,
                meeting_at_utc TEXT NOT NULL,
                remind_at_utc TEXT NOT NULL,
                status TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                next_retry_at_utc TEXT,
                last_error TEXT,
                created_at_utc TEXT NOT NULL,
                sent_at_utc TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_reminders_status_remind
                ON reminders (status, remind_at_utc);
            ",
        )?;
        Ok(())
    }

    /// Creates a reminder or returns an existing active one with the same title and meeting time.
    pub fn create_reminder(&self, req: CreateReminderRequest) -> Result<Reminder> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT id FROM reminders WHERE title = ?1 AND meeting_at_utc = ?2 AND status IN ('pending', 'sent') LIMIT 1",
                params![req.title, req.meeting_at_utc.to_rfc3339()],
                |row| row.get(0),
            )
            .optional()?;

        if let Some(id) = existing_id {
            return Self::get_by_id_locked(&conn, &id)?
                .context("existing reminder disappeared during insert");
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now();
        conn.execute(
            "
            INSERT INTO reminders (
                id, title, source, meeting_url, meeting_at_utc, remind_at_utc,
                status, attempts, next_retry_at_utc, last_error, created_at_utc, sent_at_utc
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 0, NULL, NULL, ?7, NULL)
            ",
            params![
                id,
                req.title,
                req.source,
                req.meeting_url,
                req.meeting_at_utc.to_rfc3339(),
                req.remind_at_utc.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )?;

        Self::get_by_id_locked(&conn, &id)?.context("inserted reminder missing")
    }

    /// Lists reminders ordered by scheduled reminder timestamp.
    pub fn list_reminders(&self, include_done: bool) -> Result<Vec<Reminder>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if include_done {
            "SELECT id, title, source, meeting_url, meeting_at_utc, remind_at_utc, status, attempts, next_retry_at_utc, last_error, created_at_utc, sent_at_utc
             FROM reminders ORDER BY remind_at_utc ASC"
        } else {
            "SELECT id, title, source, meeting_url, meeting_at_utc, remind_at_utc, status, attempts, next_retry_at_utc, last_error, created_at_utc, sent_at_utc
             FROM reminders WHERE status = 'pending' ORDER BY remind_at_utc ASC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], Self::row_to_reminder)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Cancels a pending reminder by ID or unique ID prefix.
    pub fn cancel_reminder(&self, id_or_prefix: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let affected = conn.execute(
            "UPDATE reminders SET status = 'cancelled' WHERE (id = ?1 OR id LIKE ?2) AND status = 'pending'",
            params![id_or_prefix, format!("{}%", id_or_prefix)],
        )?;
        Ok(affected > 0)
    }

    /// Expires stale reminders past `missed_grace_secs` and returns due reminders ready to send.
    pub fn claim_due_reminders(
        &self,
        now_utc: DateTime<Utc>,
        missed_grace_secs: i64,
    ) -> Result<Vec<Reminder>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, source, meeting_url, meeting_at_utc, remind_at_utc, status, attempts, next_retry_at_utc, last_error, created_at_utc, sent_at_utc
             FROM reminders WHERE status = 'pending' AND remind_at_utc <= ?1 ORDER BY remind_at_utc ASC",
        )?;
        let candidates: Vec<Reminder> = stmt
            .query_map(params![now_utc.to_rfc3339()], Self::row_to_reminder)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut due = Vec::new();
        for r in candidates {
            let grace_deadline = r.meeting_at_utc + Duration::seconds(missed_grace_secs);
            if now_utc > grace_deadline {
                conn.execute(
                    "UPDATE reminders SET status = 'missed', last_error = 'missed grace window elapsed' WHERE id = ?1",
                    params![r.id],
                )?;
                continue;
            }
            if let Some(next_retry) = r.next_retry_at_utc {
                if next_retry > now_utc {
                    continue;
                }
            }
            due.push(r);
        }
        Ok(due)
    }

    /// Marks a reminder as delivered.
    pub fn mark_sent(&self, id: &str, sent_at: DateTime<Utc>) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE reminders SET status = 'sent', sent_at_utc = ?2, last_error = NULL, next_retry_at_utc = NULL WHERE id = ?1",
            params![id, sent_at.to_rfc3339()],
        )?;
        Ok(())
    }

    /// Records a delivery error with exponential backoff, transitioning to `failed` at max attempts.
    pub fn record_failure(
        &self,
        id: &str,
        err: &str,
        max_attempts: u32,
        retry_base_secs: u64,
        now_utc: DateTime<Utc>,
    ) -> Result<ReminderStatus> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let current_attempts: u32 = conn.query_row(
            "SELECT attempts FROM reminders WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        let next_attempts = current_attempts + 1;

        if next_attempts >= max_attempts {
            conn.execute(
                "UPDATE reminders SET status = 'failed', attempts = ?2, last_error = ?3, next_retry_at_utc = NULL WHERE id = ?1",
                params![id, next_attempts, err],
            )?;
            return Ok(ReminderStatus::Failed);
        }

        let shift = (next_attempts - 1).min(10);
        let delay_secs = retry_base_secs.saturating_mul(1_u64 << shift);
        let next_retry = now_utc + Duration::seconds(delay_secs as i64);
        conn.execute(
            "UPDATE reminders SET attempts = ?2, last_error = ?3, next_retry_at_utc = ?4 WHERE id = ?1",
            params![id, next_attempts, err, next_retry.to_rfc3339()],
        )?;
        Ok(ReminderStatus::Pending)
    }

    fn get_by_id_locked(conn: &Connection, id: &str) -> Result<Option<Reminder>> {
        conn.query_row(
            "SELECT id, title, source, meeting_url, meeting_at_utc, remind_at_utc, status, attempts, next_retry_at_utc, last_error, created_at_utc, sent_at_utc
             FROM reminders WHERE id = ?1",
            params![id],
            Self::row_to_reminder,
        )
        .optional()
        .map_err(Into::into)
    }

    fn row_to_reminder(row: &rusqlite::Row<'_>) -> rusqlite::Result<Reminder> {
        let meeting_raw: String = row.get(4)?;
        let remind_raw: String = row.get(5)?;
        let status_raw: String = row.get(6)?;
        let next_retry_raw: Option<String> = row.get(8)?;
        let created_raw: String = row.get(10)?;
        let sent_raw: Option<String> = row.get(11)?;

        Ok(Reminder {
            id: row.get(0)?,
            title: row.get(1)?,
            source: row.get(2)?,
            meeting_url: row.get(3)?,
            meeting_at_utc: parse_utc(&meeting_raw)?,
            remind_at_utc: parse_utc(&remind_raw)?,
            status: ReminderStatus::from_db(&status_raw),
            attempts: row.get(7)?,
            next_retry_at_utc: next_retry_raw.as_deref().map(parse_utc).transpose()?,
            last_error: row.get(9)?,
            created_at_utc: parse_utc(&created_raw)?,
            sent_at_utc: sent_raw.as_deref().map(parse_utc).transpose()?,
        })
    }
}

fn parse_utc(raw: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_deduplicates_and_claims_due_reminders() {
        let store = ReminderStore::open_in_memory().unwrap();
        let now = Utc::now();
        let req = CreateReminderRequest {
            title: "Standup".to_string(),
            source: "email".to_string(),
            meeting_url: Some("https://meet.google.com/abc-defg-hij".to_string()),
            meeting_at_utc: now + Duration::minutes(20),
            remind_at_utc: now - Duration::seconds(5),
        };
        let first = store.create_reminder(req.clone()).unwrap();
        let dup = store.create_reminder(req).unwrap();
        assert_eq!(first.id, dup.id);

        let due = store.claim_due_reminders(now, 900).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, first.id);

        store.mark_sent(&first.id, now).unwrap();
        assert!(store.claim_due_reminders(now, 900).unwrap().is_empty());
    }

    #[test]
    fn marks_expired_reminders_missed_and_applies_backoff() {
        let store = ReminderStore::open_in_memory().unwrap();
        let now = Utc::now();

        let expired = store
            .create_reminder(CreateReminderRequest {
                title: "Old Call".to_string(),
                source: "whatsapp".to_string(),
                meeting_url: None,
                meeting_at_utc: now - Duration::minutes(30),
                remind_at_utc: now - Duration::minutes(45),
            })
            .unwrap();

        let active = store
            .create_reminder(CreateReminderRequest {
                title: "Active Call".to_string(),
                source: "email".to_string(),
                meeting_url: None,
                meeting_at_utc: now + Duration::minutes(10),
                remind_at_utc: now - Duration::seconds(1),
            })
            .unwrap();

        let due = store.claim_due_reminders(now, 900).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, active.id);

        let all = store.list_reminders(true).unwrap();
        let old = all.into_iter().find(|r| r.id == expired.id).unwrap();
        assert_eq!(old.status, ReminderStatus::Missed);

        let st1 = store.record_failure(&active.id, "smtp timeout", 2, 5, now).unwrap();
        assert_eq!(st1, ReminderStatus::Pending);
        assert!(store.claim_due_reminders(now, 900).unwrap().is_empty());

        let later = now + Duration::seconds(10);
        assert_eq!(store.claim_due_reminders(later, 900).unwrap().len(), 1);
        let st2 = store.record_failure(&active.id, "smtp timeout", 2, 5, later).unwrap();
        assert_eq!(st2, ReminderStatus::Failed);
    }
}
