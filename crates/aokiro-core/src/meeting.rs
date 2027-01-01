use crate::models::MeetingCandidate;
use chrono::{DateTime, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Extracts meeting candidates from free-form email or WhatsApp text.
pub fn extract_meetings_from_text(
    source: &str,
    title_hint: &str,
    body: &str,
    reference_utc: DateTime<Utc>,
    tz: Tz,
) -> Vec<MeetingCandidate> {
    let combined = format!("{}\n{}", title_hint, body);
    let url = extract_meeting_url(&combined);
    let has_keyword = contains_meeting_keyword(&combined);

    if url.is_none() && !has_keyword {
        return Vec::new();
    }

    let ref_local = reference_utc.with_timezone(&tz);
    let Some(meeting_local) = parse_datetime_hint(&combined, ref_local, tz) else {
        // Still surface explicit video call links even if no clock time was parsed, defaulting +1h if urgent.
        if let Some(found_url) = url {
            return vec![MeetingCandidate {
                title: clean_title(title_hint, "Scheduled Video Call"),
                source: source.to_string(),
                meeting_url: Some(found_url),
                meeting_at_utc: reference_utc + Duration::hours(1),
                snippet: make_snippet(body),
            }];
        }
        return Vec::new();
    };

    vec![MeetingCandidate {
        title: clean_title(title_hint, "Meeting"),
        source: source.to_string(),
        meeting_url: url,
        meeting_at_utc: meeting_local.with_timezone(&Utc),
        snippet: make_snippet(body),
    }]
}

/// Parses `.ics` calendar payloads for VEVENT entries.
pub fn extract_meetings_from_ics(source: &str, ics_text: &str, tz: Tz) -> Vec<MeetingCandidate> {
    let unfolded = unfold_ics(ics_text);
    let mut results = Vec::new();
    let mut in_event = false;
    let mut summary = String::new();
    let mut dtstart_raw = String::new();
    let mut location = String::new();
    let mut description = String::new();
    let mut url_prop = String::new();

    for line in unfolded.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            summary.clear();
            dtstart_raw.clear();
            location.clear();
            description.clear();
            url_prop.clear();
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VEVENT") {
            if in_event {
                if let Some(meeting_utc) = parse_ics_dtstart(&dtstart_raw, tz) {
                    let link_haystack = format!("{} {} {}", url_prop, location, description);
                    let meeting_url = extract_meeting_url(&link_haystack);
                    results.push(MeetingCandidate {
                        title: clean_title(&summary, "Calendar Meeting"),
                        source: source.to_string(),
                        meeting_url,
                        meeting_at_utc: meeting_utc,
                        snippet: make_snippet(&description),
                    });
                }
            }
            in_event = false;
            continue;
        }
        if !in_event {
            continue;
        }
        if let Some((key_part, val)) = trimmed.split_once(':') {
            let prop_name = key_part.split(';').next().unwrap_or("").to_ascii_uppercase();
            match prop_name.as_str() {
                "SUMMARY" => summary = val.trim().to_string(),
                "DTSTART" => dtstart_raw = trimmed.to_string(),
                "LOCATION" => location = val.trim().to_string(),
                "DESCRIPTION" => description = val.replace("\\n", " "),
                "URL" => url_prop = val.trim().to_string(),
                _ => {}
            }
        }
    }

    results
}

/// Deduplicates meetings that point to the same URL or same title + minute.
pub fn deduplicate_meetings(items: Vec<MeetingCandidate>) -> Vec<MeetingCandidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let minute_bucket = item.meeting_at_utc.timestamp() / 60;
        let key = if let Some(url) = &item.meeting_url {
            format!("url:{}", url.to_lowercase())
        } else {
            format!("title:{}:{}", item.title.to_lowercase(), minute_bucket)
        };
        if seen.insert(key) {
            out.push(item);
        }
    }
    out.sort_by_key(|m| m.meeting_at_utc);
    out
}

pub fn extract_meeting_url(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"https?://(?:meet\.google\.com/[a-zA-Z0-9-]+|[a-zA-Z0-9.-]*zoom\.us/[jw]/[0-9A-Za-z?=&_-]+|teams\.microsoft\.com/l/meetup-join/[^\s<>()]+)",
        )
        .unwrap()
    });
    re.find(text)
        .map(|m| m.as_str().trim_end_matches(&['.', ',', ')', ']'][..]).to_string())
}

fn contains_meeting_keyword(text: &str) -> bool {
    let lower = text.to_lowercase();
    const KEYWORDS: &[&str] = &[
        "google meet",
        "zoom meeting",
        "zoom call",
        "teams meeting",
        "meeting invite",
        "calendar invite",
        "standup",
        "sync up",
        "sync-up",
        "huddle",
        "interview",
        "video call",
        "meet at",
        "meet hai",
        "call at",
        "call pe",
        "meeting at",
        "meeting on",
    ];
    KEYWORDS.iter().any(|k| lower.contains(k))
}

fn parse_datetime_hint(
    text: &str,
    ref_local: DateTime<Tz>,
    tz: Tz,
) -> Option<DateTime<Tz>> {
    // 1. Explicit ISO date + time: 2027-01-02 16:30 or 2027-01-02T16:30
    static ISO_RE: OnceLock<Regex> = OnceLock::new();
    let iso_re = ISO_RE.get_or_init(|| {
        Regex::new(r"\b(\d{4}-\d{2}-\d{2})[T\s](\d{1,2}:\d{2})(?:\s*([AaPp][Mm]))?\b").unwrap()
    });
    if let Some(cap) = iso_re.captures(text) {
        if let Ok(date) = NaiveDate::parse_from_str(&cap[1], "%Y-%m-%d") {
            if let Some(time) = parse_clock_str(&cap[2], cap.get(3).map(|m| m.as_str())) {
                return resolve_local_dt(date, time, tz);
            }
        }
    }

    // 2. Named month date + optional time: e.g. "Jan 2, 2027 4:30 PM", "30th DECEMBER 2026", "2 January 2027 · 3:00 - 8:00pm"
    static MONTH_RE: OnceLock<Regex> = OnceLock::new();
    let month_re = MONTH_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:(\d{1,2})(?:st|nd|rd|th)?\s+(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*|(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\s+(\d{1,2})(?:st|nd|rd|th)?\b)(?:,?\s*(\d{4})\b)?(?:\s*(?:at|@|on|\u{00b7}|,|-)?\s*(\d{1,2}(?::\d{2})?)\s*([ap]m)?(?:\s*(?:-|\u{2013}|to)\s*\d{1,2}(?::\d{2})?\s*([ap]m))?)?").unwrap()
    });
    if let Some(cap) = month_re.captures(text) {
        let (day_s, mon_s) = if cap.get(1).is_some() {
            (&cap[1], &cap[2])
        } else {
            (&cap[4], &cap[3])
        };
        if let (Ok(day), Some(month)) = (day_s.parse::<u32>(), parse_month_abbrev(mon_s)) {
            let explicit_year = cap.get(5).and_then(|y| y.as_str().parse::<i32>().ok());
            let mut year = explicit_year.unwrap_or_else(|| {
                ref_local
                    .format("%Y")
                    .to_string()
                    .parse()
                    .unwrap_or(2027)
            });
            let ampm = cap.get(7).or_else(|| cap.get(8)).map(|m| m.as_str());
            let time = cap
                .get(6)
                .and_then(|t| parse_clock_str(t.as_str(), ampm))
                .or_else(|| extract_standalone_clock(text))
                .unwrap_or_else(|| NaiveTime::from_hms_opt(10, 0, 0).unwrap());

            if let Some(mut dt) = NaiveDate::from_ymd_opt(year, month, day)
                .and_then(|d| resolve_local_dt(d, time, tz))
            {
                if explicit_year.is_none() && dt < ref_local - Duration::days(30) {
                    year += 1;
                    if let Some(next_dt) = NaiveDate::from_ymd_opt(year, month, day)
                        .and_then(|d| resolve_local_dt(d, time, tz))
                    {
                        dt = next_dt;
                    }
                }
                return Some(dt);
            }
        }
    }

    // 3. Relative day + time: "today", "aaj", "tomorrow", "kal"
    let lower = text.to_lowercase();
    let day_offset = if lower.contains("tomorrow") || lower.contains("kal") {
        Some(1)
    } else if lower.contains("today") || lower.contains("aaj") {
        Some(0)
    } else {
        None
    };

    if let Some(time) = extract_standalone_clock(text) {
        let base_date = ref_local.date_naive();
        let date = match day_offset {
            Some(offset) => base_date + Duration::days(offset),
            None => {
                if let Some(today_dt) = resolve_local_dt(base_date, time, tz) {
                    if today_dt >= ref_local - Duration::minutes(15) {
                        return Some(today_dt);
                    }
                }
                base_date + Duration::days(1)
            }
        };
        return resolve_local_dt(date, time, tz);
    }

    None
}

fn extract_standalone_clock(text: &str) -> Option<NaiveTime> {
    static TIME_RE: OnceLock<Regex> = OnceLock::new();
    let time_re = TIME_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(\d{1,2}:\d{2})\s*([ap]m)?(?:\s*(?:-|\u{2013}|to)\s*\d{1,2}(?::\d{2})?\s*([ap]m))?\b|\b(\d{1,2})\s*([ap]m)\b").unwrap()
    });
    let cap = time_re.captures(text)?;
    if let Some(t) = cap.get(1) {
        let ampm = cap.get(2).or_else(|| cap.get(3)).map(|m| m.as_str());
        parse_clock_str(t.as_str(), ampm)
    } else {
        parse_clock_str(cap.get(4)?.as_str(), cap.get(5).map(|m| m.as_str()))
    }
}

fn parse_clock_str(raw: &str, ampm: Option<&str>) -> Option<NaiveTime> {
    let (h_str, m_str) = if let Some((h, m)) = raw.split_once(':') {
        (h, m)
    } else {
        (raw, "00")
    };
    let mut hour: u32 = h_str.parse().ok()?;
    let minute: u32 = m_str.parse().ok()?;
    if minute > 59 || hour > 23 {
        return None;
    }
    if let Some(ap) = ampm {
        let lower = ap.to_ascii_lowercase();
        if hour == 0 || hour > 12 {
            return None;
        }
        if lower == "pm" && hour != 12 {
            hour += 12;
        } else if lower == "am" && hour == 12 {
            hour = 0;
        }
    }
    NaiveTime::from_hms_opt(hour, minute, 0)
}

fn parse_month_abbrev(mon: &str) -> Option<u32> {
    match &mon.to_ascii_lowercase()[..3.min(mon.len())] {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn resolve_local_dt(date: NaiveDate, time: NaiveTime, tz: Tz) -> Option<DateTime<Tz>> {
    let naive = NaiveDateTime::new(date, time);
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(dt),
        LocalResult::None => None,
    }
}

fn unfold_ics(raw: &str) -> String {
    raw.replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "")
}

fn parse_ics_dtstart(line: &str, default_tz: Tz) -> Option<DateTime<Utc>> {
    let (key_part, val_raw) = line.split_once(':')?;
    let val = val_raw.trim();

    if val.ends_with('Z') {
        let clean = val.trim_end_matches('Z');
        let naive = NaiveDateTime::parse_from_str(clean, "%Y%m%dT%H%M%S").ok()?;
        return Some(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    }

    if let Ok(naive) = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S") {
        let event_tz = key_part
            .split(';')
            .find_map(|p| p.strip_prefix("TZID="))
            .and_then(|name| name.parse::<Tz>().ok())
            .unwrap_or(default_tz);
        return resolve_local_dt(naive.date(), naive.time(), event_tz).map(|d| d.with_timezone(&Utc));
    }

    if let Ok(date) = NaiveDate::parse_from_str(val, "%Y%m%d") {
        let time = NaiveTime::from_hms_opt(9, 0, 0)?;
        return resolve_local_dt(date, time, default_tz).map(|d| d.with_timezone(&Utc));
    }

    None
}

fn clean_title(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else if trimmed.chars().count() > 90 {
        let prefix: String = trimmed.chars().take(87).collect();
        format!("{}...", prefix)
    } else {
        trimmed.to_string()
    }
}

fn make_snippet(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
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
    fn extracts_google_meet_with_hinglish_tomorrow_time() {
        let tz: Tz = "Asia/Kolkata".parse().unwrap();
        let ref_utc = Utc.with_ymd_and_hms(2027, 1, 2, 4, 0, 0).unwrap();
        let found = extract_meetings_from_text(
            "whatsapp:Rahul",
            "Rahul",
            "Kal 4:30 PM pe meet hai https://meet.google.com/abc-defg-hij",
            ref_utc,
            tz,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].meeting_url.as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
        let local = found[0].meeting_at_utc.with_timezone(&tz);
        assert_eq!(local.format("%Y-%m-%d %H:%M").to_string(), "2027-01-03 16:30");
    }

    #[test]
    fn parses_ics_vevent_with_tzid() {
        let tz: Tz = "Asia/Kolkata".parse().unwrap();
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Product Sync\r\nDTSTART;TZID=Asia/Kolkata:20270105T113000\r\nDESCRIPTION:Join https://zoom.us/j/123456789\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let events = extract_meetings_from_ics("email", ics, tz);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Product Sync");
        assert_eq!(
            events[0].meeting_url.as_deref(),
            Some("https://zoom.us/j/123456789")
        );
        let local = events[0].meeting_at_utc.with_timezone(&tz);
        assert_eq!(local.format("%Y-%m-%d %H:%M").to_string(), "2027-01-05 11:30");
    }

    #[test]
    fn handles_ordinals_year_rollover_and_time_ranges() {
        let tz: Tz = "Asia/Kolkata".parse().unwrap();
        let ref_dec = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();

        let rollover = extract_meetings_from_text(
            "whatsapp:GDG",
            "GDG",
            "Create a scheduled Google Meet link for January 2 at 3 PM",
            ref_dec,
            tz,
        );
        assert_eq!(
            rollover[0].meeting_at_utc.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string(),
            "2027-01-02 15:00"
        );

        let ordinal = extract_meetings_from_text(
            "whatsapp:Project",
            "Project",
            "MONTHLY MEETING 30th DECEMBER 2026 9:00 PM https://meet.google.com/jtc-dfxf-htc",
            ref_dec,
            tz,
        );
        assert_eq!(
            ordinal[0].meeting_at_utc.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string(),
            "2026-12-30 21:00"
        );

        let range = extract_meetings_from_text(
            "whatsapp:GDG",
            "GDG",
            "Meeting Saturday, 2 January 2027 \u{00b7} 3:00 \u{2013} 8:00pm https://meet.google.com/zvi-pjsx-hdi",
            ref_dec,
            tz,
        );
        assert_eq!(
            range[0].meeting_at_utc.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string(),
            "2027-01-02 15:00"
        );
    }
}
