use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use regex::Regex;
use scraper::{Html, Selector};
use std::collections::HashMap;
use std::sync::OnceLock;
use url::Url;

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

/// Classification of a calendar invitation or notification email.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarEventKind {
    #[default]
    Invite,
    Updated,
    Canceled,
}

/// A single changed field reported in an updated calendar notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarFieldChange {
    pub field: String,
    pub previous: Option<String>,
    pub current: String,
}

/// Parsed RFC 5545 `VEVENT` calendar invite or HTML/plain calendar notification.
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
    pub kind: CalendarEventKind,
    pub changes: Vec<CalendarFieldChange>,
    pub calendar_url: Option<String>,
    pub decoded_event_id: Option<String>,
}

/// Parse the first `VEVENT` from an `.ics` / `text/calendar` payload.
pub fn parse_ics_event(raw: &str) -> Option<IcsEvent> {
    let lines = unfold_ics_lines(raw);
    let mut method: Option<String> = None;
    let mut sequence: u32 = 0;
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
            "SEQUENCE" => {
                if let Ok(seq) = value.trim().parse::<u32>() {
                    sequence = seq;
                }
            }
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
    event.kind = if event
        .method
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("CANCEL"))
        || event.status.as_deref().is_some_and(|s| {
            s.eq_ignore_ascii_case("CANCELLED") || s.eq_ignore_ascii_case("CANCELED")
        }) {
        CalendarEventKind::Canceled
    } else if sequence > 0 {
        CalendarEventKind::Updated
    } else {
        CalendarEventKind::Invite
    };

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
    if let Some(rest) = strip_prefix_ci(trimmed, "mailto:") {
        rest.trim().to_string()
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

/// Decode a Google Calendar `eid` query parameter (base64url/standard base64) into
/// `(event_id, optional_calendar_id)`.
pub fn decode_google_calendar_eid(eid: &str) -> Option<(String, Option<String>)> {
    let cleaned: String = eid.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(&cleaned)
        .or_else(|_| URL_SAFE.decode(&cleaned))
        .or_else(|_| STANDARD_NO_PAD.decode(&cleaned))
        .or_else(|_| STANDARD.decode(&cleaned))
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let event_id = parts.next()?.to_string();
    let calendar_id = parts.next().map(ToString::to_string);
    Some((event_id, calendar_id))
}

/// Returns `true` when the calendar event's end time (or start time if end is absent)
/// is strictly before `now`.
pub fn is_calendar_event_ended(event: &IcsEvent, now: DateTime<Local>) -> bool {
    event.end.or(event.start).is_some_and(|dt| dt < now)
}

/// Parse a calendar invite or notification email, preferring `.ics` when present and falling
/// back to HTML/plain Google Calendar notification parsing (including `Updated` field diffs,
/// `Canceled` status, and `eid` link decoding).
pub fn parse_calendar_notification(
    subject: &str,
    html: Option<&str>,
    plain: Option<&str>,
    ics_raw: Option<&str>,
) -> Option<IcsEvent> {
    let subject_kind = detect_subject_kind(subject);
    let combined_body = format!(
        "{}\n{}",
        html.unwrap_or_default(),
        plain.unwrap_or_default()
    );
    let (calendar_url, decoded_event_id) = extract_calendar_eid_link(&combined_body);
    let changes = extract_calendar_changes(html, plain);

    if let Some(raw) = ics_raw {
        if let Some(mut ev) = parse_ics_event(raw) {
            if let Some(sk) = subject_kind {
                if ev.kind == CalendarEventKind::Invite || sk == CalendarEventKind::Canceled {
                    ev.kind = sk;
                }
            }
            if !changes.is_empty() {
                if ev.kind == CalendarEventKind::Invite {
                    ev.kind = CalendarEventKind::Updated;
                }
                ev.changes = changes;
            }
            if ev.calendar_url.is_none() {
                ev.calendar_url = calendar_url;
            }
            if ev.decoded_event_id.is_none() {
                ev.decoded_event_id = decoded_event_id;
            }
            if ev.conference_url.is_none() {
                ev.conference_url = extract_conference_url(&combined_body);
            }
            return Some(ev);
        }
    }

    // Fallback: HTML/plain calendar notification without an attached `.ics` part
    if subject_kind.is_none() && calendar_url.is_none() {
        return None;
    }

    let kind = subject_kind.unwrap_or(if !changes.is_empty() {
        CalendarEventKind::Updated
    } else {
        CalendarEventKind::Invite
    });

    let summary = extract_summary_from_subject(subject);
    let plain_text = plain
        .map(ToString::to_string)
        .unwrap_or_else(|| html.map(strip_html_to_lines).unwrap_or_default());

    let when_line = extract_labeled_field(&plain_text, &["when", "time"]);
    let where_line = extract_labeled_field(&plain_text, &["where", "location"]);
    let organizer_line = extract_labeled_field(&plain_text, &["organizer", "who"]);
    let (start, end) = when_line
        .as_deref()
        .map(parse_human_time_range)
        .unwrap_or((None, None));

    let organizer = organizer_line.as_deref().and_then(parse_person_line);
    let attendees = extract_attendees_from_text(&plain_text);
    let conference_url = extract_conference_url(&combined_body);

    Some(IcsEvent {
        uid: decoded_event_id.clone().unwrap_or_default(),
        summary,
        description: None,
        location: where_line,
        conference_url,
        start,
        end,
        start_raw: when_line,
        end_raw: None,
        all_day: false,
        rrule: None,
        organizer,
        attendees,
        status: match kind {
            CalendarEventKind::Canceled => Some("CANCELLED".to_string()),
            _ => Some("CONFIRMED".to_string()),
        },
        method: match kind {
            CalendarEventKind::Canceled => Some("CANCEL".to_string()),
            _ => Some("REQUEST".to_string()),
        },
        kind,
        changes,
        calendar_url,
        decoded_event_id,
    })
}

fn detect_subject_kind(subject: &str) -> Option<CalendarEventKind> {
    let lower = subject.trim().to_ascii_lowercase();
    if lower.starts_with("canceled event:")
        || lower.starts_with("cancelled event:")
        || lower.starts_with("canceled:")
        || lower.starts_with("cancelled:")
    {
        return Some(CalendarEventKind::Canceled);
    }
    if lower.starts_with("updated invitation:")
        || lower.starts_with("updated invitation with note:")
        || lower.starts_with("updated event:")
    {
        return Some(CalendarEventKind::Updated);
    }
    if lower.starts_with("invitation:") || lower.starts_with("invitation with note:") {
        return Some(CalendarEventKind::Invite);
    }
    None
}

fn extract_summary_from_subject(subject: &str) -> String {
    let mut s = subject.trim();
    for prefix in [
        "Updated invitation with note:",
        "Updated invitation:",
        "Updated event:",
        "Canceled event:",
        "Cancelled event:",
        "Canceled:",
        "Cancelled:",
        "Invitation with note:",
        "Invitation:",
    ] {
        if let Some(rest) = strip_prefix_ci(s, prefix) {
            s = rest.trim();
            break;
        }
    }
    // Strip trailing "@ Thu May 1, 2026 ..." date suffix common in Google Calendar subjects
    if let Some((head, _)) = s.split_once(" @ ") {
        let trimmed = head.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if s.is_empty() {
        "Calendar Event".to_string()
    } else {
        s.to_string()
    }
}

fn extract_calendar_eid_link(text: &str) -> (Option<String>, Option<String>) {
    static CAL_LINK_RE: OnceLock<Regex> = OnceLock::new();
    let re = CAL_LINK_RE.get_or_init(|| {
        Regex::new(r#"https?://calendar\.google\.com/calendar/event\?[^\s"'<>]+"#)
            .expect("valid calendar link regex")
    });
    for mat in re.find_iter(text) {
        let url_str = mat.as_str().replace("&amp;", "&");
        if let Ok(url) = Url::parse(&url_str) {
            if let Some((_, eid)) = url.query_pairs().find(|(k, _)| k == "eid") {
                let decoded = decode_google_calendar_eid(&eid).map(|(id, _)| id);
                return (Some(url_str), decoded);
            }
        }
    }
    (None, None)
}

fn extract_calendar_changes(html: Option<&str>, plain: Option<&str>) -> Vec<CalendarFieldChange> {
    let mut changes = Vec::new();

    // 1. HTML strikethrough diff detection (<del> / <s> / line-through next to current value)
    if let Some(h) = html {
        let doc = Html::parse_document(h);
        let row_sel = Selector::parse("tr, p, div").expect("valid selector");
        let del_sel =
            Selector::parse("del, s, strike, [style*='line-through']").expect("valid selector");

        for row in doc.select(&row_sel) {
            // Only inspect leaf-ish rows that contain a strikethrough element
            let Some(del_el) = row.select(&del_sel).next() else {
                continue;
            };
            if row.select(&row_sel).count() > 3 {
                continue;
            }
            let prev = collapse_ws(&del_el.text().collect::<String>());
            let full = collapse_ws(&row.text().collect::<String>());
            if prev.is_empty() || full.len() <= prev.len() {
                continue;
            }

            let lower_full = full.to_ascii_lowercase();
            let field = if lower_full.contains("when") || lower_full.contains("time") {
                "When"
            } else if lower_full.contains("where") || lower_full.contains("location") {
                "Where"
            } else if lower_full.contains("summary") || lower_full.contains("title") {
                "Title"
            } else {
                "Changed"
            };

            // Remove the label and previous value to isolate the new value
            let mut remainder = full.replace(&prev, "").trim().to_string();
            for prefix in [
                "When:",
                "When",
                "Where:",
                "Where",
                "Time:",
                "Location:",
                "Changed:",
            ] {
                if let Some(rest) = strip_prefix_ci(&remainder, prefix) {
                    remainder = rest.trim().to_string();
                }
            }
            let current = remainder
                .trim_matches([':', '→', '-', ' '])
                .trim()
                .to_string();
            if !current.is_empty()
                && !changes
                    .iter()
                    .any(|c: &CalendarFieldChange| c.field == field && c.current == current)
            {
                changes.push(CalendarFieldChange {
                    field: field.to_string(),
                    previous: Some(prev),
                    current,
                });
            }
        }
    }

    // 2. Plain text "Changed:" / "When: <new> (was <old>)" fallback
    if changes.is_empty() {
        if let Some(p) = plain {
            for line in p.lines() {
                let trimmed = line.trim();
                if let Some(rest) = strip_prefix_ci(trimmed, "Changed:") {
                    let rest = rest.trim();
                    if let Some((field, val)) = rest.split_once(':') {
                        let f = field.trim();
                        let v = val.trim();
                        if !f.is_empty() && !v.is_empty() {
                            changes.push(CalendarFieldChange {
                                field: f.to_string(),
                                previous: None,
                                current: v.to_string(),
                            });
                        }
                    } else if !rest.is_empty() {
                        changes.push(CalendarFieldChange {
                            field: "Changed".to_string(),
                            previous: None,
                            current: rest.to_string(),
                        });
                    }
                } else if let Some((left, right)) = trimmed.split_once("->") {
                    if let Some((field, prev)) = left.split_once(':') {
                        let f = field.trim();
                        let prev = prev.trim();
                        let curr = right.trim();
                        if !f.is_empty() && !prev.is_empty() && !curr.is_empty() {
                            changes.push(CalendarFieldChange {
                                field: f.to_string(),
                                previous: Some(prev.to_string()),
                                current: curr.to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    changes
}

fn strip_html_to_lines(html: &str) -> String {
    let doc = Html::parse_document(html);
    let mut lines = Vec::new();
    for text in doc.root_element().text() {
        let t = text.trim();
        if !t.is_empty() {
            lines.push(t);
        }
    }
    lines.join("\n")
}

fn extract_labeled_field(text: &str, labels: &[&str]) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    for (idx, line) in lines.iter().enumerate() {
        for label in labels {
            let with_colon = format!("{label}:");
            if let Some(rest) = strip_prefix_ci(line, &with_colon) {
                let val = rest.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
                if let Some(next) = lines.get(idx + 1).filter(|l| !l.is_empty()) {
                    return Some((*next).to_string());
                }
            } else if line.eq_ignore_ascii_case(label) {
                if let Some(next) = lines.get(idx + 1).filter(|l| !l.is_empty()) {
                    return Some((*next).to_string());
                }
            }
        }
    }
    None
}

fn parse_person_line(raw: &str) -> Option<IcsPerson> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if lt < gt {
            let email = trimmed[lt + 1..gt].trim().to_string();
            let name_raw = trimmed[..lt].trim().trim_matches('"');
            let name = if name_raw.is_empty() {
                None
            } else {
                Some(name_raw.to_string())
            };
            if email.contains('@') {
                return Some(IcsPerson { name, email });
            }
        }
    }
    if trimmed.contains('@') {
        return Some(IcsPerson {
            name: None,
            email: trimmed
                .split_whitespace()
                .next()
                .unwrap_or(trimmed)
                .to_string(),
        });
    }
    Some(IcsPerson {
        name: Some(trimmed.to_string()),
        email: String::new(),
    })
}

fn extract_attendees_from_text(text: &str) -> Vec<IcsAttendee> {
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    let re = EMAIL_RE.get_or_init(|| {
        Regex::new(r#"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"#).expect("email regex")
    });

    let mut out = Vec::new();
    let mut in_guests = false;
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("guests")
            || lower.starts_with("who:")
            || lower.starts_with("attendees")
        {
            in_guests = true;
        } else if in_guests
            && (trimmed.is_empty() || lower.starts_with("where:") || lower.starts_with("when:"))
        {
            in_guests = false;
        }
        if in_guests {
            for mat in re.find_iter(trimmed) {
                let email = mat.as_str().to_string();
                if !out
                    .iter()
                    .any(|a: &IcsAttendee| a.email.eq_ignore_ascii_case(&email))
                {
                    out.push(IcsAttendee {
                        name: None,
                        email,
                        partstat: PartStat::NeedsAction,
                        role: None,
                    });
                }
            }
        }
    }
    out
}

fn parse_human_time_range(raw: &str) -> (Option<DateTime<Local>>, Option<DateTime<Local>>) {
    // Support ISO-like dates such as "2026-05-01 10:00 - 10:30" or "2026-05-01T10:00:00Z"
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw.trim()) {
        return (Some(dt.with_timezone(&Local)), None);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M") {
        let dt = Local.from_local_datetime(&naive).earliest();
        return (dt, None);
    }
    (None, None)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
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

    #[test]
    fn decode_google_calendar_eid_decodes_event_and_calendar_ids() {
        let eid = URL_SAFE_NO_PAD.encode("evt_abc123 user@example.com");
        assert_eq!(
            decode_google_calendar_eid(&eid),
            Some((
                "evt_abc123".to_string(),
                Some("user@example.com".to_string())
            ))
        );
        let eid_only = STANDARD.encode("evt_solo_99");
        assert_eq!(
            decode_google_calendar_eid(&eid_only),
            Some(("evt_solo_99".to_string(), None))
        );
        assert_eq!(decode_google_calendar_eid("   "), None);
    }

    #[test]
    fn is_calendar_event_ended_compares_end_or_start_against_now() {
        let now = Local::now();
        let past_ev = IcsEvent {
            start: Some(now - chrono::Duration::hours(2)),
            end: Some(now - chrono::Duration::hours(1)),
            ..IcsEvent::default()
        };
        assert!(is_calendar_event_ended(&past_ev, now));

        let future_ev = IcsEvent {
            start: Some(now + chrono::Duration::hours(1)),
            end: Some(now + chrono::Duration::hours(2)),
            ..IcsEvent::default()
        };
        assert!(!is_calendar_event_ended(&future_ev, now));

        let ongoing_ev = IcsEvent {
            start: Some(now - chrono::Duration::minutes(15)),
            end: Some(now + chrono::Duration::minutes(15)),
            ..IcsEvent::default()
        };
        assert!(!is_calendar_event_ended(&ongoing_ev, now));
    }

    #[test]
    fn parse_calendar_notification_handles_html_fallback_updated_diffs_and_canceled() {
        let eid = URL_SAFE_NO_PAD.encode("evt_777 team@example.com");
        let html = format!(
            r#"<html><body>
              <table>
                <tr><td>When</td><td><del>Thu May 1, 10:00am</del> Fri May 2, 2:00pm</td></tr>
                <tr><td>Where</td><td>Room B / https://meet.google.com/xyz-abcd-efg</td></tr>
              </table>
              <a href="https://calendar.google.com/calendar/event?action=VIEW&amp;eid={eid}">View on Google Calendar</a>
            </body></html>"#
        );

        let updated = parse_calendar_notification(
            "Updated invitation: Design Review @ Fri May 2, 2026 2pm",
            Some(&html),
            None,
            None,
        )
        .expect("should parse updated html notification");
        assert_eq!(updated.kind, CalendarEventKind::Updated);
        assert_eq!(updated.summary, "Design Review");
        assert_eq!(updated.decoded_event_id.as_deref(), Some("evt_777"));
        assert!(updated.calendar_url.is_some());
        assert_eq!(
            updated.conference_url.as_deref(),
            Some("https://meet.google.com/xyz-abcd-efg")
        );
        assert!(updated.changes.iter().any(|c| {
            c.field == "When"
                && c.previous.as_deref() == Some("Thu May 1, 10:00am")
                && c.current.contains("Fri May 2, 2:00pm")
        }));

        let canceled = parse_calendar_notification(
            "Canceled event: Standup @ Mon May 4, 2026",
            None,
            Some("When: 2026-05-04 09:00\nWhere: Zoom"),
            None,
        )
        .expect("should parse canceled notification");
        assert_eq!(canceled.kind, CalendarEventKind::Canceled);
        assert_eq!(canceled.summary, "Standup");
        assert_eq!(canceled.location.as_deref(), Some("Zoom"));

        // Non-calendar email returns None
        assert!(
            parse_calendar_notification("Weekly Newsletter", Some("<p>Hi</p>"), None, None)
                .is_none()
        );
    }

    #[test]
    fn strip_prefix_ci_and_calendar_helpers_handle_multibyte_utf8_boundaries() {
        // '\u{a0}' occupies bytes 7..9, straddling prefix length 8 ("Changed:")
        let nbsp_line = "1234567\u{a0}rest";
        assert_eq!(strip_prefix_ci(nbsp_line, "Changed:"), None);
        assert_eq!(strip_prefix_ci("会議予定: Sync", "Changed:"), None);
        assert_eq!(strip_prefix_ci("changed: Time", "Changed:"), Some(" Time"));

        // Ensure strip_mailto and extract_summary_from_subject never panic on multibyte UTF-8
        assert_eq!(strip_mailto("会议室@example.com"), "会议室@example.com");
        assert_eq!(
            extract_summary_from_subject("1234567\u{a0}Meeting"),
            "1234567\u{a0}Meeting"
        );
        // Full notification parse with NBSP/CJK lines does not panic
        let _ = parse_calendar_notification(
            "Invitation: 会議\u{a0}Sync",
            None,
            Some("1234567\u{a0}foo\nWhen: 2026-05-04 09:00"),
            None,
        );
    }
}
