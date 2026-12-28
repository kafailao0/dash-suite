//! Cross-dash URL routing (`gdocs-dash`, `drive-dash`, browser), priority event link extraction
//! for `O` `LinkPickerModal`, and Google Calendar `--event` URL/`eid` base64 decoding.

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use dash_ui::modals::{LinkItem, LinkPickerModal};
use url::Url;

use crate::models::CalendarEvent;

/// Routing target for opening a URL from `cal-dash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossDashTarget {
    GdocsDash(String),
    DriveDash(String),
    Browser(String),
}

/// Classify a URL for sibling `dash-suite` handoff (`gdocs-dash` for Docs/Sheets,
/// `drive-dash` for Drive, browser for everything else).
pub fn classify_cross_dash_url(url: &str) -> CrossDashTarget {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://docs.google.com/document/d/")
        || lower.starts_with("https://docs.google.com/spreadsheets/d/")
        || lower.starts_with("https://docs.google.com/document/u/")
        || lower.starts_with("https://docs.google.com/spreadsheets/u/")
    {
        return CrossDashTarget::GdocsDash(trimmed.to_string());
    }
    if lower.starts_with("https://drive.google.com/") {
        return CrossDashTarget::DriveDash(trimmed.to_string());
    }
    CrossDashTarget::Browser(trimmed.to_string())
}

/// Resolve a sibling `dash-suite` binary (`gdocs-dash`, `drive-dash`, etc.) by checking
/// the directory containing the current executable first, then `$PATH`.
pub fn resolve_sibling_binary(bin_name: &str) -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Decode a CLI `--event` argument accepting:
/// - Raw Google Calendar event ID
/// - iCalendar UID (`iCalUID`)
/// - Google Calendar event URL (`https://calendar.google.com/calendar/event?eid=<base64>` or
///   `.../calendar/u/0/r/eventedit/<base64>`)
pub fn parse_event_cli_arg(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(url) = Url::parse(trimmed) {
        if let Some(host) = url.host_str() {
            if host.eq_ignore_ascii_case("calendar.google.com")
                || host.eq_ignore_ascii_case("www.google.com")
            {
                // 1. Query param `?eid=<base64>`
                if let Some((_, eid)) = url.query_pairs().find(|(k, _)| k == "eid") {
                    if let Some(decoded_id) = decode_calendar_eid(&eid) {
                        return decoded_id;
                    }
                }
                // 2. Path `.../eventedit/<base64>`
                if let Some(segs) = url.path_segments() {
                    let parts: Vec<&str> = segs.collect();
                    if let Some(pos) = parts
                        .iter()
                        .position(|s| s.eq_ignore_ascii_case("eventedit"))
                    {
                        if let Some(b64) = parts.get(pos + 1) {
                            if let Some(decoded_id) = decode_calendar_eid(b64) {
                                return decoded_id;
                            }
                        }
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

/// Base64-decode a Google Calendar `eid` token (standard or URL-safe, padded or unpadded)
/// and extract the first whitespace-delimited token (`<event_id>`).
pub fn decode_calendar_eid(eid: &str) -> Option<String> {
    let clean = eid.trim();
    if clean.is_empty() {
        return None;
    }
    let decoded_bytes = URL_SAFE_NO_PAD
        .decode(clean)
        .or_else(|_| URL_SAFE.decode(clean))
        .or_else(|_| STANDARD_NO_PAD.decode(clean))
        .or_else(|_| STANDARD.decode(clean))
        .ok()?;
    let text = String::from_utf8(decoded_bytes).ok()?;
    let first = text.split_whitespace().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}

/// Extract priority-ordered, deduplicated [`LinkItem`] entries for `O` `LinkPickerModal`:
/// 1. Google Meet (`hangout_link`)
/// 2. Attached Google Docs / Sheets / Slides / Drive (`all_attachments`)
/// 3. Physical location Google Maps links (`google_maps_url_for_location`)
/// 4. Google Calendar web link (`html_link`) + remaining HTML & plain-text URLs
pub fn collect_event_links(ev: &CalendarEvent) -> Vec<LinkItem> {
    let mut out: Vec<LinkItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_unique = |label: String, url: String| {
        let clean = url.trim().to_string();
        if !(clean.starts_with("http://") || clean.starts_with("https://")) {
            return;
        }
        let key = clean.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(key) {
            out.push(LinkItem::new(label, clean));
        }
    };

    // Priority 1: Google Meet
    if let Some(ref meet) = ev.hangout_link {
        let label = format!(
            "Join Meet ({})",
            ev.short_meet_label().unwrap_or_else(|| meet.clone())
        );
        push_unique(label, meet.clone());
    }

    // Priority 2: Attached Docs / Sheets / Slides / Drive
    for att in ev.all_attachments() {
        push_unique(att.title, att.file_url);
    }

    // Priority 3: Google Maps links for physical locations
    for loc in ev.all_locations() {
        if let Some(maps_url) = CalendarEvent::google_maps_url_for_location(&loc) {
            push_unique(format!("Map: {loc}"), maps_url);
        }
    }

    // Priority 4: Calendar web link + remaining HTML links & plain-text URLs
    if let Some(ref html_url) = ev.html_link {
        push_unique("Open in Google Calendar".to_string(), html_url.clone());
    }

    let mut osc8_extra: Vec<LinkItem> = Vec::new();
    for (label, url) in &ev.html_links {
        osc8_extra.push(LinkItem::new(label.clone(), url.clone()));
    }
    let mut combined = String::new();
    combined.push_str(&ev.summary);
    combined.push('\n');
    if let Some(ref loc) = ev.location {
        combined.push_str(loc);
        combined.push('\n');
    }
    if let Some(ref desc) = ev.description {
        combined.push_str(desc);
        combined.push('\n');
    }

    for item in LinkPickerModal::extract_links(&combined, &osc8_extra) {
        push_unique(item.label, item.url);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_cross_dash_url_routes_docs_sheets_drive_and_browser() {
        assert!(matches!(
            classify_cross_dash_url("https://docs.google.com/document/d/abc123/edit"),
            CrossDashTarget::GdocsDash(_)
        ));
        assert!(matches!(
            classify_cross_dash_url("https://docs.google.com/spreadsheets/d/xyz/edit#gid=0"),
            CrossDashTarget::GdocsDash(_)
        ));
        assert!(matches!(
            classify_cross_dash_url("https://drive.google.com/file/d/123/view"),
            CrossDashTarget::DriveDash(_)
        ));
        assert!(matches!(
            classify_cross_dash_url("https://meet.google.com/abc-defg-hij"),
            CrossDashTarget::Browser(_)
        ));
    }

    #[test]
    fn parse_event_cli_arg_decodes_calendar_eid_urls_and_passes_through_raw_ids() {
        let raw_payload = "event123abc user@example.com";
        let b64_nopad = URL_SAFE_NO_PAD.encode(raw_payload.as_bytes());
        let b64_std = STANDARD.encode(raw_payload.as_bytes());

        let url1 = format!("https://calendar.google.com/calendar/event?eid={b64_nopad}");
        assert_eq!(parse_event_cli_arg(&url1), "event123abc");

        let url2 = format!("https://calendar.google.com/calendar/u/0/r/eventedit/{b64_std}");
        assert_eq!(parse_event_cli_arg(&url2), "event123abc");

        assert_eq!(parse_event_cli_arg("raw_event_id_42"), "raw_event_id_42");
        assert_eq!(
            parse_event_cli_arg("uid-xyz@google.com"),
            "uid-xyz@google.com"
        );
    }
}
