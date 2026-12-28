//! Month calendar grid view (5-day workweek or 7-day full week) with work-location hints
//! and per-cell event strips.

use chrono::{Datelike, NaiveDate};
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::icons;
use crate::models::{month_grid_weeks, now_local, CalendarEvent, RsvpStatus, WorkLocationType};
use crate::ui::status_bar::truncate_display;

/// Parameters for rendering the Month grid view.
pub struct MonthGridProps<'a> {
    pub selected_date: NaiveDate,
    pub seven_day_mode: bool,
    pub visible_events: &'a [&'a CalendarEvent],
    pub selected_event_id: Option<&'a str>,
    pub cursor_visible: bool,
}

/// Render the Month view into `area`.
pub fn render_month_grid(area: Rect, buf: &mut Buffer, props: &MonthGridProps<'_>) {
    if area.width < 25 || area.height < 7 {
        return;
    }

    // Clear area with transparent base style
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    let today = now_local().date_naive();
    let year = props.selected_date.year();
    let month = props.selected_date.month();
    let num_cols: usize = if props.seven_day_mode { 7 } else { 5 };
    let headers: &[&str] = if props.seven_day_mode {
        &["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
    } else {
        &["Mon", "Tue", "Wed", "Thu", "Fri"]
    };

    // Column geometry: num_cols columns separated by (num_cols - 1) vertical `│` dividers
    let dividers = (num_cols - 1) as u16;
    let avail_w = area.width.saturating_sub(dividers);
    let base_col_w = (avail_w / num_cols as u16).max(5);
    let rem_w = avail_w.saturating_sub(base_col_w * num_cols as u16);

    let mut cols: Vec<(u16, u16)> = Vec::with_capacity(num_cols);
    let mut cx = area.x;
    for i in 0..num_cols {
        let cw = (base_col_w + u16::from((i as u16) < rem_w))
            .min((area.x + area.width).saturating_sub(cx));
        cols.push((cx, cw));
        cx = cx.saturating_add(cw + 1);
    }

    let border_style = Style::default().fg(theme::MOCHA_SURFACE1);

    // Row 0: weekday headers separated by │
    let header_y = area.y;
    for (ci, &(x, w)) in cols.iter().enumerate() {
        if ci > 0 && x > area.x {
            buf[(x - 1, header_y)]
                .set_symbol("│")
                .set_style(border_style);
        }
        let label = headers[ci];
        let pad = usize::from(w).saturating_sub(label.width()) / 2;
        buf.set_line(
            x + pad as u16,
            header_y,
            &Line::from(Span::styled(
                label,
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::BOLD),
            )),
            w.saturating_sub(pad as u16),
        );
    }

    // Row 1: horizontal separator ─ with ┼ intersections
    let sep_y = area.y + 1;
    for x in area.x..area.x + area.width {
        buf[(x, sep_y)].set_symbol("─").set_style(border_style);
    }
    for &(x, _) in cols.iter().skip(1) {
        if x > area.x {
            buf[(x - 1, sep_y)].set_symbol("┼").set_style(border_style);
        }
    }

    // Weeks
    let all_weeks = month_grid_weeks(year, month, props.seven_day_mode);
    // In 5-day mode, drop trailing/leading weeks that have zero Mon..Fri days in this month
    let weeks: Vec<Vec<NaiveDate>> = all_weeks
        .into_iter()
        .map(|w| w.into_iter().take(num_cols).collect::<Vec<_>>())
        .filter(|w| props.seven_day_mode || w.iter().any(|d| d.month() == month))
        .collect();
    if weeks.is_empty() {
        return;
    }

    let body_top = area.y + 2;
    let body_h = (area.y + area.height).saturating_sub(body_top);
    if body_h == 0 {
        return;
    }

    let num_rows = weeks.len();
    let approx_row_h = body_h / num_rows as u16;
    let draw_row_seps = approx_row_h >= 2 && body_h >= (num_rows as u16 * 2 - 1);
    let sep_rows = if draw_row_seps {
        (num_rows - 1) as u16
    } else {
        0
    };
    let usable_h = body_h.saturating_sub(sep_rows);
    let base_cell_h = (usable_h / num_rows as u16).max(1);
    let rem_h = usable_h.saturating_sub(base_cell_h * num_rows as u16);

    let mut cur_y = body_top;
    for (ri, week) in weeks.iter().enumerate() {
        let cell_h = (base_cell_h + u16::from((ri as u16) < rem_h))
            .min((area.y + area.height).saturating_sub(cur_y));
        if cell_h == 0 {
            break;
        }

        // Draw vertical column dividers for this row band
        for y in cur_y..cur_y + cell_h {
            for &(x, _) in cols.iter().skip(1) {
                if x > area.x {
                    buf[(x - 1, y)].set_symbol("│").set_style(border_style);
                }
            }
        }

        for (ci, &date) in week.iter().enumerate() {
            let (x, w) = cols[ci];
            let cell_rect = Rect::new(x, cur_y, w, cell_h);
            render_day_cell(
                cell_rect,
                buf,
                date,
                month,
                today,
                props.selected_date,
                props.visible_events,
                props.selected_event_id,
                props.cursor_visible,
            );
        }

        cur_y = cur_y.saturating_add(cell_h);
        if draw_row_seps && ri + 1 < num_rows && cur_y < area.y + area.height {
            for x in area.x..area.x + area.width {
                buf[(x, cur_y)].set_symbol("─").set_style(border_style);
            }
            for &(x, _) in cols.iter().skip(1) {
                if x > area.x {
                    buf[(x - 1, cur_y)].set_symbol("┼").set_style(border_style);
                }
            }
            cur_y = cur_y.saturating_add(1);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_day_cell(
    rect: Rect,
    buf: &mut Buffer,
    date: NaiveDate,
    active_month: u32,
    today: NaiveDate,
    selected_date: NaiveDate,
    visible_events: &[&CalendarEvent],
    selected_event_id: Option<&str>,
    cursor_visible: bool,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }

    let in_month = date.month() == active_month;
    let is_selected = date == selected_date;
    let is_today = date == today;

    // Collect day's work location and ordered events
    let mut work_loc: Option<&WorkLocationType> = None;
    let mut day_events: Vec<&CalendarEvent> = Vec::new();
    for &ev in visible_events {
        if !ev.occurs_on_date(date) {
            continue;
        }
        if ev.event_type == "workingLocation" {
            if let Some(ref wl) = ev.work_location {
                work_loc = Some(wl);
            }
        } else {
            day_events.push(ev);
        }
    }
    day_events.sort_by(|a, b| {
        let a_all = a.is_all_day_banner();
        let b_all = b.is_all_day_banner();
        b_all
            .cmp(&a_all)
            .then_with(|| a.start_minutes(date).cmp(&b.start_minutes(date)))
            .then_with(|| b.end_minutes(date).cmp(&a.end_minutes(date)))
            .then_with(|| {
                (a.self_rsvp == RsvpStatus::Declined).cmp(&(b.self_rsvp == RsvpStatus::Declined))
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    // Row 0 of cell: Day header
    let header_bg = if is_selected {
        theme::TINT_SELECTION_BG
    } else {
        Color::Reset
    };
    if is_selected {
        for x in rect.x..rect.x + rect.width {
            buf[(x, rect.y)].set_symbol(" ").set_bg(header_bg);
        }
    }

    let day_span = if is_selected {
        Span::styled(
            format!(" {} ", date.day()),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        )
    } else if is_today {
        Span::styled(
            format!(" {} ", date.day()),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_PEACH)
                .add_modifier(Modifier::BOLD),
        )
    } else if in_month {
        Span::styled(
            format!(" {}", date.day()),
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        let label = if date.day() == 1 && rect.width >= 7 {
            format!(" {} 1", date.format("%b"))
        } else {
            format!(" {}", date.day())
        };
        Span::styled(
            label,
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(header_bg),
        )
    };

    let day_w = day_span.content.width() as u16;
    buf.set_line(rect.x, rect.y, &Line::from(day_span), rect.width);

    // Right-aligned hints on header row: `Today ` (when selected & today & w >= 12) + WorkLoc icon (w >= 9)
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if is_selected && is_today && rect.width >= 12 {
        right_spans.push(Span::styled(
            "Today ",
            Style::default()
                .fg(theme::MOCHA_PEACH)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(wl) = work_loc {
        if rect.width >= 9 {
            let icon = match wl {
                WorkLocationType::Home => icons::HOME,
                WorkLocationType::Office(_) => icons::OFFICE,
                WorkLocationType::Custom(_) => icons::PIN,
            };
            let wl_color = if is_today {
                theme::MOCHA_PEACH
            } else {
                theme::MOCHA_TEAL
            };
            right_spans.push(Span::styled(
                format!("{icon} "),
                Style::default().fg(wl_color).bg(header_bg),
            ));
        }
    }
    if !right_spans.is_empty() {
        let rline = Line::from(right_spans);
        let rw = rline.width() as u16;
        if day_w + rw <= rect.width {
            let rx = rect.x + rect.width - rw;
            buf.set_line(rx, rect.y, &rline, rw);
        }
    }

    // Event strips in remaining cell_h - 1 rows
    let avail_rows = usize::from(rect.height.saturating_sub(1));
    if avail_rows == 0 || day_events.is_empty() {
        return;
    }

    let (show_count, overflow_count, start_idx) = if day_events.len() > avail_rows {
        let visible_slots = avail_rows.saturating_sub(1);
        let sel_pos = if is_selected {
            selected_event_id
                .and_then(|sid| day_events.iter().position(|e| e.id == sid))
                .unwrap_or(0)
        } else {
            0
        };
        let window_start = if visible_slots == 0 {
            0
        } else if sel_pos >= visible_slots {
            (sel_pos + 1 - visible_slots).min(day_events.len().saturating_sub(visible_slots))
        } else {
            0
        };
        let hidden = day_events.len().saturating_sub(visible_slots);
        (visible_slots, hidden, window_start)
    } else {
        (day_events.len(), 0, 0)
    };

    for (row_idx, ev) in day_events
        .iter()
        .skip(start_idx)
        .take(show_count)
        .enumerate()
    {
        let y = rect.y + 1 + row_idx as u16;
        let is_ev_selected = is_selected && selected_event_id == Some(ev.id.as_str());
        let style = month_event_style(ev, is_ev_selected, in_month);

        let cursor = if is_ev_selected {
            if cursor_visible {
                "▶ "
            } else {
                "  "
            }
        } else {
            " "
        };
        let raw_text = if ev.event_type == "outOfOffice" {
            format!("{cursor}{} {}", icons::OOO, ev.summary)
        } else if ev.is_all_day_banner() {
            format!("{cursor}{} {}", icons::CALENDAR, ev.summary)
        } else {
            let hhmm = ev
                .start_local()
                .map(|dt| dt.format("%H:%M").to_string())
                .unwrap_or_else(|| "     ".to_string());
            format!("{cursor}{hhmm} {}", ev.summary)
        };

        // Pad to cell width for clean pill/selection fills
        let display = truncate_display(&raw_text, usize::from(rect.width));
        for x in rect.x..rect.x + rect.width {
            buf[(x, y)].set_symbol(" ").set_style(style);
        }
        buf.set_line(
            rect.x,
            y,
            &Line::from(Span::styled(display, style)),
            rect.width,
        );
    }

    if overflow_count > 0 {
        let y = rect.y + 1 + show_count as u16;
        if y < rect.y + rect.height {
            let more = format!(" +{overflow_count} more");
            let text = truncate_display(&more, usize::from(rect.width));
            buf.set_line(
                rect.x,
                y,
                &Line::from(Span::styled(
                    text,
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::BOLD),
                )),
                rect.width,
            );
        }
    }
}

/// Color priority for Month view event strips:
/// Selected > OOO > All-day > Declined > Out-of-month > NeedsAction > Tentative > FocusTime > Accepted/default.
pub fn month_event_style(ev: &CalendarEvent, is_selected: bool, in_month: bool) -> Style {
    if is_selected {
        return Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_BLUE)
            .add_modifier(Modifier::BOLD);
    }
    if ev.event_type == "outOfOffice" {
        return Style::default()
            .fg(theme::MOCHA_MAROON)
            .bg(theme::MOCHA_SURFACE0)
            .add_modifier(Modifier::BOLD);
    }
    if ev.is_all_day_banner() {
        return Style::default()
            .fg(theme::MOCHA_YELLOW)
            .bg(theme::MOCHA_SURFACE0)
            .add_modifier(Modifier::BOLD);
    }
    if ev.self_rsvp == RsvpStatus::Declined {
        return Style::default()
            .fg(theme::MOCHA_OVERLAY0)
            .add_modifier(Modifier::CROSSED_OUT);
    }
    if !in_month {
        return Style::default().fg(theme::MOCHA_OVERLAY1);
    }
    match ev.self_rsvp {
        RsvpStatus::NeedsAction => Style::default().fg(theme::MOCHA_YELLOW),
        RsvpStatus::Tentative => Style::default().fg(theme::MOCHA_PEACH),
        _ if ev.event_type == "focusTime" => Style::default().fg(theme::MOCHA_TEAL),
        _ => Style::default().fg(theme::MOCHA_BLUE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{clamp_weekday_for_5day, set_active_tz};

    fn make_ev(id: &str, event_type: &str, all_day: bool, rsvp: RsvpStatus) -> CalendarEvent {
        CalendarEvent {
            id: id.to_string(),
            ical_uid: None,
            summary: id.to_string(),
            description: None,
            location: None,
            start_rfc3339: if all_day {
                None
            } else {
                Some("2026-07-15T10:00:00-07:00".to_string())
            },
            end_rfc3339: if all_day {
                None
            } else {
                Some("2026-07-15T11:00:00-07:00".to_string())
            },
            start_date: if all_day {
                NaiveDate::from_ymd_opt(2026, 7, 15)
            } else {
                None
            },
            end_date: if all_day {
                NaiveDate::from_ymd_opt(2026, 7, 16)
            } else {
                None
            },
            all_day,
            event_type: event_type.to_string(),
            work_location: None,
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: None,
            recurrence_rules: Vec::new(),
            hangout_link: None,
            html_link: None,
            self_rsvp: rsvp,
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
        }
    }

    #[test]
    fn month_grid_renders_5day_and_7day_and_overflow() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let date = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let e1 = make_ev("Standup", "default", false, RsvpStatus::Accepted);
        let e2 = make_ev("Design Review", "default", false, RsvpStatus::NeedsAction);
        let e3 = make_ev("OOO Trip", "outOfOffice", true, RsvpStatus::Accepted);
        let e4 = make_ev("Focus Block", "focusTime", false, RsvpStatus::Accepted);
        let refs = vec![&e1, &e2, &e3, &e4];

        // 5-day mode
        let area = Rect::new(0, 0, 80, 20);
        let mut buf = Buffer::empty(area);
        render_month_grid(
            area,
            &mut buf,
            &MonthGridProps {
                selected_date: date,
                seven_day_mode: false,
                visible_events: &refs,
                selected_event_id: Some("Standup"),
                cursor_visible: true,
            },
        );
        let header: String = (0..area.width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(header.contains("Mon"));
        assert!(header.contains("Fri"));
        assert!(!header.contains("Sun"));

        // 7-day mode
        let mut buf7 = Buffer::empty(area);
        render_month_grid(
            area,
            &mut buf7,
            &MonthGridProps {
                selected_date: date,
                seven_day_mode: true,
                visible_events: &refs,
                selected_event_id: Some("Standup"),
                cursor_visible: true,
            },
        );
        let header7: String = (0..area.width).map(|x| buf7[(x, 0)].symbol()).collect();
        assert!(header7.contains("Sun"));
        assert!(header7.contains("Sat"));

        // 5-day clamping check on Saturday/Sunday
        let sat = NaiveDate::from_ymd_opt(2026, 7, 18).unwrap();
        let sun = NaiveDate::from_ymd_opt(2026, 7, 19).unwrap();
        let fri = NaiveDate::from_ymd_opt(2026, 7, 17).unwrap();
        assert_eq!(clamp_weekday_for_5day(sat), fri);
        assert_eq!(clamp_weekday_for_5day(sun), fri);
    }

    #[test]
    fn month_event_style_priority_matches_spec() {
        let ooo = make_ev("ooo", "outOfOffice", true, RsvpStatus::Accepted);
        let allday = make_ev("ad", "default", true, RsvpStatus::Accepted);
        let declined = make_ev("dec", "default", false, RsvpStatus::Declined);
        let pending = make_ev("pend", "default", false, RsvpStatus::NeedsAction);
        let focus = make_ev("foc", "focusTime", false, RsvpStatus::Accepted);

        assert_eq!(
            month_event_style(&ooo, true, true).bg,
            Some(theme::MOCHA_BLUE)
        );
        assert_eq!(
            month_event_style(&ooo, false, true).fg,
            Some(theme::MOCHA_MAROON)
        );
        assert_eq!(
            month_event_style(&allday, false, true).fg,
            Some(theme::MOCHA_YELLOW)
        );
        assert!(month_event_style(&declined, false, true)
            .add_modifier
            .contains(Modifier::CROSSED_OUT));
        assert_eq!(
            month_event_style(&pending, false, false).fg,
            Some(theme::MOCHA_OVERLAY1)
        );
        assert_eq!(
            month_event_style(&pending, false, true).fg,
            Some(theme::MOCHA_YELLOW)
        );
        assert_eq!(
            month_event_style(&focus, false, true).fg,
            Some(theme::MOCHA_TEAL)
        );
    }
}
