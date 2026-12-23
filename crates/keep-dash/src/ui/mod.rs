//! UI rendering, card stream, modals, and formatting helpers for `keep-dash`.

pub mod login;
pub mod modals;
pub mod stream;

use chrono::{DateTime, Datelike, Local, Utc};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Format a UTC timestamp into a compact card header date:
/// - `HH:MM` for today
/// - `MM/DD` for dates in the current year
/// - `YYYY-MM-DD` for prior years
pub fn format_compact_card_date(ts: DateTime<Utc>, now: DateTime<Local>) -> String {
    let dt: DateTime<Local> = ts.with_timezone(&Local);
    let today = now.date_naive();
    let d = dt.date_naive();
    if d == today {
        dt.format("%H:%M").to_string()
    } else if dt.year() == now.year() {
        dt.format("%m/%d").to_string()
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

/// Truncate a string to at most `max_width` terminal columns without trailing padding.
pub fn truncate_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let target = max_width - 1;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > target {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Word-wrap a single line of text to `width` columns using exact `unicode_width`,
/// preserving explicit empty lines and never exceeding `width` columns even for
/// double-width CJK characters.
pub fn wrap_text_line(line: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    if line.is_empty() {
        return vec![String::new()];
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;

    while start < chars.len() {
        let mut col_w = 0usize;
        let mut end = start;
        let mut last_space: Option<usize> = None;

        while end < chars.len() {
            let ch = chars[end];
            let cw = ch.width().unwrap_or(1);
            if col_w + cw > width {
                break;
            }
            col_w += cw;
            if ch.is_whitespace() {
                last_space = Some(end);
            }
            end += 1;
        }

        if end == start {
            // Single character wider than `width` (only possible when width == 1)
            end = start + 1;
        } else if end < chars.len() {
            if let Some(sp) = last_space {
                if sp > start {
                    end = sp + 1;
                }
            }
        }

        let seg: String = chars[start..end].iter().collect();
        out.push(seg.trim_end_matches(' ').to_string());
        start = end;
    }

    out
}
