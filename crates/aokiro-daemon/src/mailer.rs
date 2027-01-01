use aokiro_core::config::AppConfig;
use aokiro_core::models::Reminder;
use anyhow::{bail, Context, Result};
use lettre::message::{header::ContentType, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::process::Command;

/// Sends reminder and test emails over SMTP.
#[derive(Clone)]
pub struct SmtpMailer {
    cfg: AppConfig,
}

impl SmtpMailer {
    pub fn new(cfg: AppConfig) -> Self {
        Self { cfg }
    }

    pub async fn send_reminder(&self, reminder: &Reminder) -> Result<()> {
        let local_meeting = reminder.meeting_at_utc.with_timezone(&self.cfg.timezone);
        let subject = format!(
            "[Reminder] {} at {}",
            reminder.title,
            local_meeting.format("%I:%M %p %Z")
        );

        let url_line = reminder
            .meeting_url
            .as_deref()
            .map(|u| format!("Join link: {}\n", u))
            .unwrap_or_default();
        let url_html = reminder
            .meeting_url
            .as_deref()
            .map(|u| format!("<p><strong>Join Link:</strong> <a href=\"{0}\">{0}</a></p>", escape_html(u)))
            .unwrap_or_default();

        let plain = format!(
            "Upcoming meeting reminder from aokiro-update\n\nTitle: {}\nTime: {}\nSource: {}\n{}\nSent by your localhost aokiro-daemon.",
            reminder.title,
            local_meeting.format("%Y-%m-%d %I:%M %p %Z"),
            reminder.source,
            url_line
        );

        let html = format!(
            "<div style=\"font-family:sans-serif;line-height:1.5\">\
             <h2>Meeting Reminder</h2>\
             <p><strong>Title:</strong> {}</p>\
             <p><strong>Time:</strong> {}</p>\
             <p><strong>Source:</strong> {}</p>\
             {}\
             <hr/><small>Sent automatically by your localhost aokiro-daemon.</small>\
             </div>",
            escape_html(&reminder.title),
            escape_html(&local_meeting.format("%Y-%m-%d %I:%M %p %Z").to_string()),
            escape_html(&reminder.source),
            url_html
        );

        self.send_email(&subject, &plain, &html).await?;
        notify_desktop(&reminder.title, &local_meeting.format("%I:%M %p").to_string());
        Ok(())
    }

    pub async fn send_test_email(&self) -> Result<()> {
        let subject = "[aokiro-update] Localhost Reminder Test";
        let plain = "Your localhost aokiro-daemon SMTP configuration is working properly.";
        let html = "<p>Your localhost <strong>aokiro-daemon</strong> SMTP configuration is working properly.</p>";
        self.send_email(subject, plain, html).await
    }

    async fn send_email(&self, subject: &str, plain: &str, html: &str) -> Result<()> {
        if !self.cfg.has_smtp_config() {
            bail!("SMTP credentials are not configured in .env");
        }

        let from: Mailbox = self
            .cfg
            .email_from
            .parse()
            .with_context(|| format!("invalid GHOST_EMAIL_FROM: {}", self.cfg.email_from))?;
        let to: Mailbox = self
            .cfg
            .email_to
            .parse()
            .with_context(|| format!("invalid GHOST_EMAIL_TO: {}", self.cfg.email_to))?;

        let email = Message::builder()
            .from(from)
            .to(to)
            .subject(subject)
            .multipart(
                MultiPart::alternative()
                    .singlepart(SinglePart::plain(plain.to_string()))
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(html.to_string()),
                    ),
            )
            .context("failed to build email message")?;

        let creds = Credentials::new(
            self.cfg.smtp_username.clone(),
            self.cfg.smtp_password.clone(),
        );

        let builder = match self.cfg.smtp_tls.as_str() {
            "tls" | "smtps" => AsyncSmtpTransport::<Tokio1Executor>::relay(&self.cfg.smtp_host)?,
            _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.cfg.smtp_host)?,
        };

        let mailer = builder
            .port(self.cfg.smtp_port)
            .credentials(creds)
            .build();

        mailer.send(email).await.context("SMTP delivery failed")?;
        Ok(())
    }
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Best-effort desktop notification on Linux alongside email delivery.
fn notify_desktop(title: &str, time_label: &str) {
    let _ = Command::new("notify-send")
        .arg("Meeting Reminder")
        .arg(format!("{} at {}", title, time_label))
        .spawn();
}
