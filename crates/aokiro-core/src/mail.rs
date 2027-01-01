use crate::config::AppConfig;
use crate::meeting::{deduplicate_meetings, extract_meeting_url, extract_meetings_from_ics, extract_meetings_from_text};
use crate::models::{MailSummary, MeetingCandidate, SpamCandidate};
use anyhow::{anyhow, bail, Context, Result};
use async_imap::Session;
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mail_parser::{MessageParser, MimeHeaders};
use regex::Regex;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use std::sync::{Arc, OnceLock};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

type ImapStream = TlsStream<TcpStream>;

/// Aggregated result from scanning the user's IMAP inbox.
#[derive(Debug, Default)]
pub struct InboxScanResult {
    pub total_scanned: usize,
    pub important_mails: Vec<MailSummary>,
    pub spam_candidates: Vec<SpamCandidate>,
    pub meetings: Vec<MeetingCandidate>,
}

/// Evaluates whether an email is likely spam or promotional noise.
pub fn classify_spam(
    uid: u32,
    from: &str,
    subject: &str,
    body_preview: &str,
    has_unsubscribe: bool,
    vip_senders: &[String],
) -> Option<SpamCandidate> {
    let from_lower = from.to_lowercase();
    if vip_senders.iter().any(|vip| !vip.is_empty() && from_lower.contains(vip)) {
        return None;
    }

    let combined = format!("{} {}", subject, body_preview).to_lowercase();
    if extract_meeting_url(&combined).is_some()
        || combined.contains("calendar invite")
        || combined.contains("invitation:")
    {
        return None;
    }

    const PROTECTED_ACCOUNT_HINTS: &[&str] = &[
        "accounts.google.com",
        "security alert",
        "sign-in",
        "verification code",
        "one-time password",
        "otp",
        "shared some google account data",
        "transaction debit",
        "account has been credited",
    ];
    if PROTECTED_ACCOUNT_HINTS
        .iter()
        .any(|h| from_lower.contains(h) || combined.contains(h))
    {
        return None;
    }

    let mut score: u32 = 0;
    let mut reasons: Vec<&'static str> = Vec::new();

    if has_unsubscribe {
        score += 2;
        reasons.push("List-Unsubscribe header");
    }

    const BULK_SENDER_HINTS: &[&str] = &["noreply", "no-reply", "newsletter", "marketing", "promo", "deals@"];
    if BULK_SENDER_HINTS.iter().any(|h| from_lower.contains(h)) {
        score += 1;
        reasons.push("bulk sender address");
    }

    const PROMO_TERMS: &[&str] = &[
        "unsubscribe",
        "limited time offer",
        "exclusive deal",
        "promo code",
        "flat 50%",
        "% off",
        "sale ends",
        "shop now",
        "view in browser",
        "manage preferences",
        "special offer",
    ];
    let promo_hits = PROMO_TERMS.iter().filter(|t| combined.contains(*t)).count();
    if promo_hits >= 2 {
        score += 2;
        reasons.push("promotional campaign terms");
    } else if promo_hits == 1 {
        score += 1;
        reasons.push("promotional phrase");
    }

    const PHISH_SCAM_TERMS: &[&str] = &[
        "you have won",
        "claim your prize",
        "claim your reward",
        "crypto airdrop",
        "urgent: verify your account",
        "lottery winner",
        "free spin",
    ];
    if PHISH_SCAM_TERMS.iter().any(|t| combined.contains(*t)) {
        score += 4;
        reasons.push("high-confidence spam/scam phrase");
    }

    if score >= 3 {
        Some(SpamCandidate {
            uid,
            from: from.to_string(),
            subject: subject.to_string(),
            reason: reasons.join(", "),
            score,
        })
    } else {
        None
    }
}

/// Connects to IMAP, scans recent unread messages, detects spam, and extracts meetings.
pub async fn scan_inbox(cfg: &AppConfig) -> Result<InboxScanResult> {
    if !cfg.has_imap_config() {
        bail!("IMAP credentials are not configured in .env");
    }

    let mut session = connect_imap(cfg).await?;
    session
        .select("INBOX")
        .await
        .context("failed to select INBOX")?;

    let mut uids: Vec<u32> = session
        .uid_search("UNSEEN")
        .await
        .context("IMAP UNSEEN search failed")?
        .into_iter()
        .collect();
    uids.sort_unstable();
    if uids.len() > cfg.mail_scan_limit {
        let start = uids.len() - cfg.mail_scan_limit;
        uids = uids[start..].to_vec();
    }

    let mut result = InboxScanResult::default();
    if uids.is_empty() {
        let _ = session.logout().await;
        return Ok(result);
    }

    let uid_set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");

    let fetches: Vec<_> = {
        let stream = session
            .uid_fetch(&uid_set, "(UID FLAGS BODY.PEEK[])")
            .await
            .context("IMAP UID FETCH failed")?;
        stream.try_collect().await.context("IMAP fetch stream error")?
    };

    let parser = MessageParser::default();
    let mut raw_meetings = Vec::new();
    let now_utc = Utc::now();

    for msg in fetches {
        let Some(uid) = msg.uid else {
            continue;
        };
        let Some(raw_bytes) = msg.body() else {
            continue;
        };
        let Some(parsed) = parser.parse(raw_bytes) else {
            continue;
        };
        result.total_scanned += 1;

        let from = format_sender(&parsed);
        let subject = parsed.subject().unwrap_or("(no subject)").to_string();
        let date_utc = parsed
            .date()
            .and_then(|d| DateTime::from_timestamp(d.to_timestamp(), 0))
            .unwrap_or(now_utc);

        let body_text = extract_readable_body(&parsed);
        let preview = collapse_preview(&body_text);
        let has_unsubscribe = parsed.header_raw("List-Unsubscribe").is_some();

        for att in parsed.attachments() {
            let is_ics = att
                .content_type()
                .map(|ct| ct.ctype() == "text" && ct.subtype() == Some("calendar"))
                .unwrap_or(false)
                || att
                    .attachment_name()
                    .map(|n| n.to_ascii_lowercase().ends_with(".ics"))
                    .unwrap_or(false);
            if is_ics {
                if let Ok(ics_text) = std::str::from_utf8(att.contents()) {
                    let mut ics_meetings =
                        extract_meetings_from_ics(&format!("email:{}", from), ics_text, cfg.timezone);
                    raw_meetings.append(&mut ics_meetings);
                }
            }
        }

        if let Some(spam) = classify_spam(
            uid,
            &from,
            &subject,
            &preview,
            has_unsubscribe,
            &cfg.vip_senders,
        ) {
            result.spam_candidates.push(spam);
            continue;
        }

        let mut text_meetings = extract_meetings_from_text(
            &format!("email:{}", from),
            &subject,
            &body_text,
            date_utc,
            cfg.timezone,
        );
        raw_meetings.append(&mut text_meetings);

        result.important_mails.push(MailSummary {
            uid,
            from,
            subject,
            date_utc,
            preview,
            is_unread: true,
        });
    }

    result.meetings = deduplicate_meetings(raw_meetings);
    result.important_mails.sort_by(|a, b| b.date_utc.cmp(&a.date_utc));

    let _ = session.logout().await;
    Ok(result)
}

/// Safely moves spam UIDs from INBOX to Trash without permanent deletion.
pub async fn move_uids_to_trash(cfg: &AppConfig, uids: &[u32]) -> Result<usize> {
    if uids.is_empty() {
        return Ok(0);
    }
    if !cfg.has_imap_config() {
        bail!("IMAP credentials are not configured in .env");
    }

    let mut session = connect_imap(cfg).await?;
    session.select("INBOX").await?;

    let uid_set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");

    let trash_folder = &cfg.imap_trash_folder;
    if session.uid_mv(&uid_set, trash_folder).await.is_err() {
        session
            .uid_copy(&uid_set, trash_folder)
            .await
            .with_context(|| format!("failed to copy spam mails to {}", trash_folder))?;
        {
            let store_stream = session.uid_store(&uid_set, "+FLAGS (\\Deleted)").await?;
            let _: Vec<_> = store_stream.try_collect().await?;
        }
        let expunge_stream = session.expunge().await?;
        let _: Vec<_> = expunge_stream.try_collect().await?;
    }

    let _ = session.logout().await;
    Ok(uids.len())
}

async fn connect_imap(cfg: &AppConfig) -> Result<Session<ImapStream>> {
    let mut root_store = RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls_config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(root_store)
            .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(tls_config));

    let tcp = TcpStream::connect((cfg.imap_host.as_str(), cfg.imap_port))
        .await
        .with_context(|| format!("failed to connect to {}:{}", cfg.imap_host, cfg.imap_port))?;
    let server_name = ServerName::try_from(cfg.imap_host.clone())
        .map_err(|_| anyhow!("invalid IMAP server name: {}", cfg.imap_host))?;
    let tls = connector.connect(server_name, tcp).await?;

    let mut client = async_imap::Client::new(tls);
    let _ = client.read_response().await;

    let session = client
        .login(&cfg.imap_username, &cfg.imap_password)
        .await
        .map_err(|(err, _)| anyhow!("IMAP login failed: {}", err))?;
    Ok(session)
}

fn format_sender(parsed: &mail_parser::Message<'_>) -> String {
    parsed
        .from()
        .and_then(|addr| addr.first())
        .map(|a| match (a.name(), a.address()) {
            (Some(name), Some(email)) => format!("{} <{}>", name, email),
            (None, Some(email)) => email.to_string(),
            (Some(name), None) => name.to_string(),
            (None, None) => "unknown".to_string(),
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn extract_readable_body(parsed: &mail_parser::Message<'_>) -> String {
    if let Some(plain) = parsed.body_text(0) {
        let trimmed = plain.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(html) = parsed.body_html(0) {
        return strip_html(&html);
    }
    String::new()
}

fn strip_html(html: &str) -> String {
    static STYLE_RE: OnceLock<Regex> = OnceLock::new();
    static SCRIPT_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();

    let style_re = STYLE_RE.get_or_init(|| Regex::new(r"(?is)<style[^>]*>.*?</style>").unwrap());
    let script_re = SCRIPT_RE.get_or_init(|| Regex::new(r"(?is)<script[^>]*>.*?</script>").unwrap());
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());

    let no_style = style_re.replace_all(html, " ");
    let no_script = script_re.replace_all(&no_style, " ");
    let no_tags = tag_re.replace_all(&no_script, " ");
    no_tags
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
}

fn collapse_preview(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 140 {
        let prefix: String = collapsed.chars().take(137).collect();
        format!("{}...", prefix)
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_promotional_mail_but_protects_vips_meetings_and_security_alerts() {
        let spam = classify_spam(
            1,
            "deals@shoppromo.example",
            "Exclusive Deal: Flat 50% OFF today",
            "Shop now before sale ends. Click unsubscribe to manage preferences.",
            true,
            &[],
        );
        assert!(spam.is_some());

        let vip_mail = classify_spam(
            2,
            "newsletter@vip-partner.com",
            "Exclusive Deal: Flat 50% OFF today",
            "Shop now and unsubscribe anytime.",
            true,
            &["vip-partner.com".to_string()],
        );
        assert!(vip_mail.is_none());

        let meeting_mail = classify_spam(
            3,
            "no-reply@calendar.example",
            "Invitation: Weekly Sync",
            "Join Google Meet: https://meet.google.com/abc-defg-hij unsubscribe",
            true,
            &[],
        );
        assert!(meeting_mail.is_none());

        let google_security = classify_spam(
            4,
            "Google <noreply-accounts@google.com>",
            "You shared some Google Account data with Twitch",
            "Manage preferences",
            true,
            &[],
        );
        assert!(google_security.is_none());

        let stripped = strip_html("<!doctype html><html><head><style>body{color:red}</style></head><body><p>Hello &amp; Welcome!</p></body></html>");
        assert_eq!(collapse_preview(&stripped), "Hello & Welcome!");
    }
}
