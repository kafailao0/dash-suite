use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Attendee participation status (`PARTSTAT`) from RFC 5545.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartStat {
    Accepted,
    Declined,
    Tentative,
    NeedsAction,
    Delegated,
    Unknown(String),
}

impl PartStat {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "ACCEPTED" => Self::Accepted,
            "DECLINED" => Self::Declined,
            "TENTATIVE" => Self::Tentative,
            "NEEDS-ACTION" => Self::NeedsAction,
            "DELEGATED" => Self::Delegated,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Accepted => "Accepted",
            Self::Declined => "Declined",
            Self::Tentative => "Tentative",
            Self::NeedsAction => "Pending",
            Self::Delegated => "Delegated",
            Self::Unknown(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsPerson {
    pub name: Option<String>,
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsAttendee {
    pub name: Option<String>,
    pub email: String,
    pub partstat: PartStat,
    pub role: Option<String>,
}

/// Parsed RFC 5545 `VEVENT` calendar invite.
#[derive(Debug, Clone, Default)]
pub struct IcsEvent {
    pub uid: String,
    pub summary: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub conference_url: Option<String>,
    pub start: Option<DateTime<Local>>,
    pub end: Option<DateTime<Local>>,
    pub start_raw: Option<String>,
    pub end_raw: Option<String>,
    pub all_day: bool,
    pub rrule: Option<String>,
    pub organizer: Option<IcsPerson>,
    pub attendees: Vec<IcsAttendee>,
    pub status: Option<String>,
    pub method: Option<String>,
}

/// Parse the first `VEVENT` from an `.ics` / `text/calendar` payload.
pub fn parse_ics_event(raw: &str) -> Option<IcsEvent> {
    let lines = unfold_ics_lines(raw);
    let mut method: Option<String> = None;
    let mut in_vevent = false;
    let mut found_vevent = false;
    let mut event = IcsEvent::default();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_vevent = true;
            found_vevent = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VEVENT") {
            if in_vevent {
                break;
            }
            continue;
        }

        let Some((name, params, value)) = parse_ics_property(&line) else {
            continue;
        };

        if !in_vevent {
            if name == "METHOD" {
                method = Some(value.to_string());
            }
            continue;
        }

        match name.as_str() {
            "UID" => event.uid = value.to_string(),
            "SUMMARY" => event.summary = unescape_ics_text(value),
            "DESCRIPTION" => event.description = Some(unescape_ics_text(value)),
            "LOCATION" => {
                let loc = unescape_ics_text(value);
                if !loc.is_empty() {
                    event.location = Some(loc);
                }
            }
            "X-GOOGLE-CONFERENCE" | "CONFERENCE" => {
                if !value.trim().is_empty() {
                    event.conference_url = Some(value.trim().to_string());
                }
            }
            "DTSTART" => {
                event.start_raw = Some(value.to_string());
                let (dt, all_day) = parse_ics_datetime(value, &params);
                event.start = dt;
                event.all_day = all_day;
            }
            "DTEND" => {
                event.end_raw = Some(value.to_string());
                let (dt, _) = parse_ics_datetime(value, &params);
                event.end = dt;
            }
            "RRULE" => event.rrule = Some(value.to_string()),
            "STATUS" => event.status = Some(value.to_string()),
            "ORGANIZER" => {
                let email = strip_mailto(value);
                let cn = params.get("CN").map(|v| unescape_ics_text(v));
                if !email.is_empty() {
                    event.organizer = Some(IcsPerson { name: cn, email });
                }
            }
            "ATTENDEE" => {
                let email = strip_mailto(value);
                if !email.is_empty() {
                    let cn = params.get("CN").map(|v| unescape_ics_text(v));
                    let partstat = params
                        .get("PARTSTAT")
                        .map(|p| PartStat::parse(p))
                        .unwrap_or(PartStat::NeedsAction);
                    let role = params.get("ROLE").cloned();
                    event.attendees.push(IcsAttendee {
                        name: cn,
                        email,
                        partstat,
                        role,
                    });
                }
            }
            _ => {}
        }
    }

    if !found_vevent {
        return None;
    }

    event.method = method;

    // Fallback: extract Meet/Zoom/Teams/Webex URL from location or description if not explicit
    if event.conference_url.is_none() {
        event.conference_url = event
            .location
            .as_deref()
            .and_then(extract_conference_url)
            .or_else(|| {
                event
                    .description
                    .as_deref()
                    .and_then(extract_conference_url)
            });
    }

    Some(event)
}

/// Unfold RFC 5545 folded lines (CRLF/LF followed by a single space or horizontal tab).
fn unfold_ics_lines(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        lines.push(line.to_string());
    }
    lines
}

fn parse_ics_property(line: &str) -> Option<(String, HashMap<String, String>, &str)> {
    // Split at the first unquoted ':'
    let mut in_quotes = false;
    let mut colon_idx = None;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon_idx = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let idx = colon_idx?;
    let left = &line[..idx];
    let value = &line[idx + 1..];

    let mut parts = split_unquoted_semicolons(left);
    if parts.is_empty() {
        return None;
    }
    let name = parts.remove(0).trim().to_ascii_uppercase();
    let mut params = HashMap::new();
    for param in parts {
        if let Some((k, v)) = param.split_once('=') {
            params.insert(
                k.trim().to_ascii_uppercase(),
                v.trim().trim_matches('"').to_string(),
            );
        }
    }
    Some((name, params, value))
}

fn split_unquoted_semicolons(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            ';' if !in_quotes => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out
}

fn parse_ics_datetime(
    value: &str,
    params: &HashMap<String, String>,
) -> (Option<DateTime<Local>>, bool) {
    let val = value.trim();

    // All-day date: YYYYMMDD
    if params
        .get("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || (val.len() == 8 && val.chars().all(|c| c.is_ascii_digit()))
    {
        if let Ok(date) = NaiveDate::parse_from_str(val, "%Y%m%d") {
            let naive = date.and_hms_opt(0, 0, 0).expect("midnight");
            let dt = Local
                .from_local_datetime(&naive)
                .earliest()
                .or_else(|| Some(Utc.from_utc_datetime(&naive).with_timezone(&Local)));
            return (dt, true);
        }
        return (None, true);
    }

    // UTC timestamp: YYYYMMDDTHHMMSSZ
    if let Some(stripped) = val.strip_suffix('Z') {
        if let Ok(naive) = NaiveDateTime::parse_from_str(stripped, "%Y%m%dT%H%M%S") {
            let utc_dt = Utc.from_utc_datetime(&naive);
            return (Some(utc_dt.with_timezone(&Local)), false);
        }
    }

    // Timestamp with TZID: DTSTART;TZID=America/New_York:20260501T100000
    if let Ok(naive) = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S") {
        if let Some(tzid) = params.get("TZID") {
            if let Ok(tz) = tzid.parse::<Tz>() {
                if let Some(zoned) = tz.from_local_datetime(&naive).earliest() {
                    return (Some(zoned.with_timezone(&Local)), false);
                }
            }
        }
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| Some(Utc.from_utc_datetime(&naive).with_timezone(&Local)));
        return (local_dt, false);
    }

    (None, false)
}

fn strip_mailto(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("mailto:") {
        trimmed[7..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn unescape_ics_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn extract_conference_url(text: &str) -> Option<String> {
    static CONF_RE: OnceLock<Regex> = OnceLock::new();
    let re = CONF_RE.get_or_init(|| {
        Regex::new(
            r#"https?://(?:meet\.google\.com/[a-z0-9-]+|[\w.-]*zoom\.us/j/[^\s<>"]+|teams\.microsoft\.com/l/meetup-join/[^\s<>"]+|[\w.-]*webex\.com/[^\s<>"]+)"#,
        )
        .expect("valid conference url regex")
    });
    re.find(text).map(|m| m.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vevent_with_tzid_rrule_conference_and_attendees() {
        let ics = concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "METHOD:REQUEST\r\n",
            "BEGIN:VEVENT\r\n",
            "UID:event-12345@example.com\r\n",
            "DTSTART;TZID=America/New_York:20260501T100000\r\n",
            "DTEND;TZID=America/New_York:20260501T103000\r\n",
            "RRULE:FREQ=WEEKLY;BYDAY=FR\r\n",
            "SUMMARY:Weekly Engineering\r\n",
            "  Sync\r\n",
            "LOCATION:Room 42 / https://meet.google.com/abc-defg-hij\r\n",
            "ORGANIZER;CN=\"Alice Example\":mailto:alice@example.com\r\n",
            "ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED;ROLE=REQ-PARTICIPANT:mailto:bob@example.com\r\n",
            "ATTENDEE;CN=Carol;PARTSTAT=TENTATIVE:mailto:carol@example.com\r\n",
            "STATUS:CONFIRMED\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        );

        let ev = parse_ics_event(ics).expect("should parse VEVENT");
        assert_eq!(ev.uid, "event-12345@example.com");
        assert_eq!(ev.summary, "Weekly Engineering Sync");
        assert_eq!(ev.method.as_deref(), Some("REQUEST"));
        assert_eq!(ev.rrule.as_deref(), Some("FREQ=WEEKLY;BYDAY=FR"));
        assert_eq!(
            ev.conference_url.as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
        assert!(!ev.all_day);
        assert!(ev.start.is_some());
        assert!(ev.end.is_some());
        assert_eq!(
            ev.end
                .unwrap()
                .signed_duration_since(ev.start.unwrap())
                .num_minutes(),
            30
        );
        assert_eq!(
            ev.organizer.as_ref().map(|o| o.email.as_str()),
            Some("alice@example.com")
        );
        assert_eq!(ev.attendees.len(), 2);
        assert_eq!(ev.attendees[0].partstat, PartStat::Accepted);
        assert_eq!(ev.attendees[1].partstat, PartStat::Tentative);
    }

    #[test]
    fn parses_utc_and_all_day_dates() {
        let ics = "\
BEGIN:VCALENDAR\n\
BEGIN:VEVENT\n\
UID:utc-1@example.com\n\
DTSTART:20260615T140000Z\n\
DTEND:20260615T150000Z\n\
SUMMARY:Launch Review\n\
END:VEVENT\n\
END:VCALENDAR\n";

        let ev = parse_ics_event(ics).expect("utc event");
        assert!(!ev.all_day);
        assert_eq!(
            ev.start
                .unwrap()
                .with_timezone(&Utc)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            "2026-06-15 14:00"
        );

        let all_day_ics = "\
BEGIN:VCALENDAR\n\
BEGIN:VEVENT\n\
UID:allday-1@example.com\n\
DTSTART;VALUE=DATE:20260704\n\
SUMMARY:Holiday\n\
END:VEVENT\n\
END:VCALENDAR\n";
        let ev2 = parse_ics_event(all_day_ics).expect("all-day event");
        assert!(ev2.all_day);
        assert!(ev2.start.is_some());
    }
}
