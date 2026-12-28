//! Chronological Schedule (Agenda) view with day headers, Today divider, Compact/Cozy modes,
//! and auto-scrolling viewport.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::icons;
use crate::models::{CalendarEvent, RsvpStatus, WorkLocationType};
use crate::ui::status_bar::truncate_display;

/// A single chronological day group rendered by [`render_schedule_view`].
pub struct ScheduleDayGroup<'a> {
    pub date: NaiveDate,
    pub is_today: bool,
    pub work_location: Option<&'a WorkLocationType>,
    pub events: Vec<&'a CalendarEvent>,
}

/// Props for rendering the chronological Schedule view.
pub struct ScheduleViewProps<'a> {
    pub days: &'a [ScheduleDayGroup<'a>],
    pub selected_date: NaiveDate,
    pub selected_event_id: Option<&'a str>,
    pub schedule_cozy: bool,
    pub conflicting_by_date: &'a HashMap<NaiveDate, HashSet<String>>,
    pub syncing: bool,
    pub spinner_tick: usize,
    pub search_query: &'a str,
    pub scroll: &'a Cell<usize>,
    pub cursor_visible: bool,
}

struct RenderedRow {
    spans: Vec<Span<'static>>,
    fill_bg: Option<Color>,
    /// True if this row is the primary event line of the currently selected event.
    is_selected_event: bool,
    /// Index of the day header line immediately preceding this event's group.
    day_header_line: Option<usize>,
    /// True if the event also has a Cozy subline directly underneath it.
    has_subline: bool,
}

/// Render the chronological Schedule view into `area`.
pub fn render_schedule_view(area: Rect, buf: &mut Buffer, props: &ScheduleViewProps<'_>) {
    if area.width < 20 || area.height < 3 {
        return;
    }

    // Clear area with transparent base style
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    // Check if there are any events at all (a lone empty Today divider still renders)
    let total_events: usize = props.days.iter().map(|d| d.events.len()).sum();
    if props.days.is_empty()
        || (total_events == 0 && (!props.search_query.is_empty() || props.syncing))
    {
        let msg = if props.syncing {
            Line::from(Span::styled(
                format!(
                    " {} Loading schedule…",
                    icons::spinner_frame(props.spinner_tick)
                ),
                Style::default()
                    .fg(theme::MOCHA_TEAL)
                    .add_modifier(Modifier::BOLD),
            ))
        } else if !props.search_query.is_empty() {
            Line::from(Span::styled(
                format!(
                    " {} No schedule events matching \"{}\".",
                    icons::SEARCH,
                    props.search_query
                ),
                Style::default().fg(theme::MOCHA_YELLOW),
            ))
        } else {
            Line::from(Span::styled(
                format!(
                    " {} No events in loaded schedule window (< / > to jump months).",
                    icons::CHECK
                ),
                Style::default().fg(theme::MOCHA_GREEN),
            ))
        };
        let cy = area.y + area.height / 2;
        buf.set_line(area.x + 1, cy, &msg, area.width.saturating_sub(2));
        return;
    }

    let total_w = usize::from(area.width);
    let mut rows: Vec<RenderedRow> = Vec::new();
    let mut selected_row_idx: Option<usize> = None;

    for group in props.days {
        let header_idx = rows.len();
        let header_color = if group.is_today {
            theme::MOCHA_PEACH
        } else if group.date == props.selected_date {
            theme::MOCHA_BLUE
        } else {
            theme::MOCHA_SAPPHIRE
        };

        let mut header_label = format!(" ── {}", group.date.format("%a, %b %-d, %Y"));
        if group.is_today {
            header_label.push_str(" · Today");
        }
        if let Some(wl) = group.work_location {
            header_label.push_str(&format!(" · {}", wl.badge_text()));
        }
        if group.events.is_empty() {
            header_label.push_str("  (No events)");
        }
        header_label.push(' ');
        let rem_dashes = total_w.saturating_sub(header_label.width() + 1);
        rows.push(RenderedRow {
            spans: vec![
                Span::styled(
                    header_label,
                    Style::default()
                        .fg(header_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "─".repeat(rem_dashes),
                    Style::default().fg(theme::MOCHA_SURFACE1),
                ),
            ],
            fill_bg: None,
            is_selected_event: false,
            day_header_line: None,
            has_subline: false,
        });

        let conflicts = props.conflicting_by_date.get(&group.date);

        for &ev in &group.events {
            let is_sel = group.date == props.selected_date
                && props.selected_event_id == Some(ev.id.as_str());
            let is_conflict = conflicts.is_some_and(|set| set.contains(&ev.id));
            let is_declined = ev.self_rsvp == RsvpStatus::Declined;

            let subline_text = if props.schedule_cozy {
                build_cozy_subline(ev)
            } else {
                None
            };
            let has_sub = subline_text.is_some();

            let row_idx = rows.len();
            if is_sel {
                selected_row_idx = Some(row_idx);
            }

            let primary_spans = build_primary_event_spans(
                ev,
                is_sel,
                props.cursor_visible,
                is_conflict,
                is_declined,
                props.schedule_cozy,
                total_w,
            );
            rows.push(RenderedRow {
                spans: primary_spans,
                fill_bg: if is_sel {
                    Some(theme::MOCHA_BLUE)
                } else {
                    None
                },
                is_selected_event: is_sel,
                day_header_line: Some(header_idx),
                has_subline: has_sub,
            });

            if let Some(sub) = subline_text {
                let sub_bg = if is_sel {
                    Some(theme::TINT_SELECTION_BG)
                } else {
                    None
                };
                let sub_style = if is_sel {
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT1)
                        .bg(theme::TINT_SELECTION_BG)
                } else if is_declined {
                    Style::default().fg(theme::MOCHA_OVERLAY0)
                } else {
                    Style::default().fg(theme::MOCHA_SUBTEXT0)
                };
                let indent = " ".repeat(19);
                let budget = total_w.saturating_sub(20);
                let text = format!("{indent}{}", truncate_display(&sub, budget));
                rows.push(RenderedRow {
                    spans: vec![Span::styled(text, sub_style)],
                    fill_bg: sub_bg,
                    is_selected_event: false,
                    day_header_line: Some(header_idx),
                    has_subline: false,
                });
            }
        }
    }

    // If only empty Today divider exists and no events exist in the whole window, add helpful hint below
    if total_events == 0 {
        rows.push(RenderedRow {
            spans: vec![Span::styled(
                format!(
                    "   {} No events in loaded schedule window (< / > to jump months).",
                    icons::CHECK
                ),
                Style::default().fg(theme::MOCHA_OVERLAY1),
            )],
            fill_bg: None,
            is_selected_event: false,
            day_header_line: None,
            has_subline: false,
        });
    }

    // Auto-scroll with margin `2.min(view_h / 3)` keeping day header above and Cozy subline below visible
    let view_h = usize::from(area.height);
    let max_scroll = rows.len().saturating_sub(view_h);
    let mut scroll = props.scroll.get().min(max_scroll);

    if let Some(sel_idx) = selected_row_idx {
        let margin = 2.min(view_h / 3);
        let top_anchor = rows[sel_idx]
            .day_header_line
            .filter(|&h| sel_idx.saturating_sub(h) <= 2)
            .unwrap_or(sel_idx);
        let bottom_anchor = if rows[sel_idx].has_subline {
            sel_idx + 1
        } else {
            sel_idx
        };

        if top_anchor < scroll.saturating_add(margin) {
            scroll = top_anchor.saturating_sub(margin);
        }
        if bottom_anchor.saturating_add(margin) >= scroll + view_h {
            scroll = bottom_anchor
                .saturating_add(margin + 1)
                .saturating_sub(view_h);
        }
        scroll = scroll.min(max_scroll);
        props.scroll.set(scroll);
    }

    // Paint visible rows
    for (screen_i, row) in rows.iter().skip(scroll).take(view_h).enumerate() {
        let y = area.y + screen_i as u16;
        if let Some(bg) = row.fill_bg {
            let fill_style = if row.is_selected_event {
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().bg(bg)
            };
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_symbol(" ").set_style(fill_style);
            }
        }
        buf.set_line(area.x, y, &Line::from(row.spans.clone()), area.width);
    }
}

fn build_primary_event_spans(
    ev: &CalendarEvent,
    is_sel: bool,
    cursor_visible: bool,
    is_conflict: bool,
    is_declined: bool,
    schedule_cozy: bool,
    total_w: usize,
) -> Vec<Span<'static>> {
    let bg = if is_sel {
        theme::MOCHA_BLUE
    } else {
        Color::Reset
    };

    let cursor_str = if is_sel && cursor_visible {
        " ▶ "
    } else {
        "   "
    };
    let cursor_style = if is_sel {
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(bg)
    };

    // 14-char time column (`🏖 OOO`, `All-day`, or `HH:MM–HH:MM`)
    let raw_time = if ev.event_type == "outOfOffice" {
        format!("{} OOO", icons::OOO)
    } else if ev.is_all_day_banner() {
        "All-day".to_string()
    } else {
        ev.time_range_display()
    };
    let time_col = pad_display_width(&truncate_display(&raw_time, 14), 14);
    let time_style = if is_sel {
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else if ev.event_type == "outOfOffice" {
        Style::default()
            .fg(theme::MOCHA_MAROON)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else if ev.is_all_day_banner() {
        Style::default().fg(theme::MOCHA_YELLOW).bg(bg)
    } else if is_declined {
        Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
    };

    let sec_tz_str = ev.secondary_time_range_display().map(|s| format!("({s}) "));
    let sec_tz_w = sec_tz_str
        .as_deref()
        .map(UnicodeWidthStr::width)
        .unwrap_or(0);

    // RSVP icon (` <icon> `)
    let (rsvp_sym, rsvp_col) = match ev.self_rsvp {
        RsvpStatus::Accepted => (icons::CHECK, theme::MOCHA_GREEN),
        RsvpStatus::Tentative => (icons::QUESTION, theme::MOCHA_PEACH),
        RsvpStatus::Declined => (icons::CROSS, theme::MOCHA_OVERLAY0),
        RsvpStatus::NeedsAction => (icons::NEEDS_ACTION, theme::MOCHA_YELLOW),
    };
    let rsvp_str = format!(" {rsvp_sym} ");
    let rsvp_style = if is_sel {
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(rsvp_col).bg(bg)
    };

    // Trailing badges: recurring, Meet, conflict
    let mut badges = String::new();
    if ev.is_recurring() {
        badges.push(' ');
        badges.push_str(icons::RECURRING);
    }
    if ev.hangout_link.is_some() {
        badges.push(' ');
        badges.push_str(icons::MEET);
    }
    if is_conflict {
        badges.push(' ');
        badges.push_str(icons::WARN);
    }

    // Inline location in Compact mode
    let compact_loc = if !schedule_cozy {
        ev.all_locations()
            .into_iter()
            .next()
            .map(|l| format!("  {} {l}", icons::PIN))
    } else {
        None
    };

    let fixed_w = 3 + 14 + sec_tz_w + rsvp_str.width() + badges.width() + 1;
    let remaining_w = total_w.saturating_sub(fixed_w);

    let (summary_text, loc_text) = if let Some(ref loc) = compact_loc {
        let loc_max = (remaining_w / 3).min(30);
        let loc_disp = truncate_display(loc, loc_max);
        let sum_budget = remaining_w.saturating_sub(loc_disp.width()).max(6);
        (truncate_display(&ev.summary, sum_budget), Some(loc_disp))
    } else {
        (truncate_display(&ev.summary, remaining_w.max(6)), None)
    };

    let summary_style = if is_sel {
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else if is_declined {
        Style::default()
            .fg(theme::MOCHA_OVERLAY0)
            .bg(bg)
            .add_modifier(Modifier::CROSSED_OUT)
    } else if ev.event_type == "focusTime" {
        Style::default().fg(theme::MOCHA_TEAL).bg(bg)
    } else if ev.event_type == "outOfOffice" {
        Style::default()
            .fg(theme::MOCHA_MAROON)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_TEXT).bg(bg)
    };

    let mut spans = vec![
        Span::styled(cursor_str.to_string(), cursor_style),
        Span::styled(time_col, time_style),
    ];
    if let Some(sec) = sec_tz_str {
        spans.push(Span::styled(
            sec,
            if is_sel {
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::MOCHA_SAPPHIRE).bg(bg)
            },
        ));
    }
    spans.push(Span::styled(rsvp_str, rsvp_style));
    spans.push(Span::styled(summary_text, summary_style));

    if !badges.is_empty() {
        spans.push(Span::styled(
            badges,
            if is_sel {
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::MOCHA_MAUVE).bg(bg)
            },
        ));
    }

    if let Some(loc) = loc_text {
        spans.push(Span::styled(
            loc,
            if is_sel {
                Style::default().fg(theme::MOCHA_CRUST).bg(bg)
            } else {
                Style::default().fg(theme::MOCHA_SUBTEXT0).bg(bg)
            },
        ));
    }

    spans
}

fn build_cozy_subline(ev: &CalendarEvent) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    let locs = ev.all_locations();
    if let Some(first) = locs.first() {
        if locs.len() > 1 {
            parts.push(format!("{} {} [+{}]", icons::PIN, first, locs.len() - 1));
        } else {
            parts.push(format!("{} {}", icons::PIN, first));
        }
    }

    if let Some(meet) = ev.short_meet_label() {
        parts.push(format!("{} {meet}", icons::MEET));
    }

    if !ev.attendees.is_empty() {
        let (a, t, d, w) = ev.attendee_acceptance_counts();
        let mut counts = Vec::new();
        if a > 0 {
            counts.push(format!("{}{a}", icons::CHECK));
        }
        if t > 0 {
            counts.push(format!("?{t}"));
        }
        if d > 0 {
            counts.push(format!("{}{d}", icons::CROSS));
        }
        if w > 0 {
            counts.push(format!("!{w}"));
        }
        let breakdown = if counts.is_empty() {
            String::new()
        } else {
            format!(" ({})", counts.join(" "))
        };
        parts.push(format!(
            "{} {}{breakdown}",
            icons::USERS,
            ev.attendees.len()
        ));
    }

    if !parts.is_empty() {
        return Some(parts.join("  ·  "));
    }

    ev.description.as_deref().and_then(|desc| {
        desc.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(ToString::to_string)
    })
}

fn pad_display_width(s: &str, target_w: usize) -> String {
    let w = s.width();
    if w >= target_w {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(target_w - w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::set_active_tz;

    #[test]
    fn schedule_view_renders_headers_today_divider_and_cozy_sublines() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let tomorrow = NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();

        let ev = CalendarEvent {
            id: "ev1".to_string(),
            ical_uid: None,
            summary: "Architecture Review".to_string(),
            description: Some("Discuss Wave 2 views".to_string()),
            location: Some("Building 43".to_string()),
            start_rfc3339: Some("2026-07-16T10:00:00-07:00".to_string()),
            end_rfc3339: Some("2026-07-16T11:00:00-07:00".to_string()),
            start_date: None,
            end_date: None,
            all_day: false,
            event_type: "default".to_string(),
            work_location: None,
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: None,
            recurrence_rules: Vec::new(),
            hangout_link: Some("https://meet.google.com/abc-defg-hij".to_string()),
            html_link: None,
            self_rsvp: RsvpStatus::Accepted,
            is_organizer: true,
            organizer_email: None,
            attendees: Vec::new(),
            conference_rooms: Vec::new(),
            conference_room_emails: Vec::new(),
            attachments: Vec::new(),
            html_links: Vec::new(),
            color_id: None,
            visibility: None,
            guests_can_modify: false,
            transparency: None,
        };

        let wl = WorkLocationType::Home;
        let groups = vec![
            ScheduleDayGroup {
                date: today,
                is_today: true,
                work_location: Some(&wl),
                events: vec![],
            },
            ScheduleDayGroup {
                date: tomorrow,
                is_today: false,
                work_location: None,
                events: vec![&ev],
            },
        ];

        let area = Rect::new(0, 0, 90, 12);
        let mut buf = Buffer::empty(area);
        let scroll = Cell::new(0);
        let conflicts = HashMap::new();
        render_schedule_view(
            area,
            &mut buf,
            &ScheduleViewProps {
                days: &groups,
                selected_date: tomorrow,
                selected_event_id: Some("ev1"),
                schedule_cozy: true,
                conflicting_by_date: &conflicts,
                syncing: false,
                spinner_tick: 0,
                search_query: "",
                scroll: &scroll,
                cursor_visible: true,
            },
        );

        let all_text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(all_text.contains("Today"));
        assert!(all_text.contains("(No events)"));
        assert!(all_text.contains("Architecture Review"));
        assert!(all_text.contains("Building 43"));
        assert!(all_text.contains("meet.google.com/abc-defg-hij"));
    }
}
