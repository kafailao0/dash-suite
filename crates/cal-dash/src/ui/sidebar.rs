//! Bottom Inspector Strip: Mini Month (or Selected Day Events for Month/Year) + Event Details.

use chrono::{Datelike, Duration, NaiveDate};
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::icons;
use crate::models::{
    format_rrule_human, month_grid_weeks, now_local, start_of_week, CalendarEvent, CalendarView,
    RsvpStatus,
};
use crate::ui::status_bar::truncate_display;
use crate::ui::week_grid::visible_dates_for_grid;

/// Render slice 4: Bottom Inspector Strip (`Length(9 if h >= 26 else 7)`).
#[allow(clippy::too_many_arguments)]
pub fn render_bottom_inspector(
    area: Rect,
    buf: &mut Buffer,
    view: CalendarView,
    selected_date: NaiveDate,
    seven_day_mode: bool,
    day_events: &[&CalendarEvent],
    selected_event: Option<&CalendarEvent>,
    moving_event: Option<&CalendarEvent>,
    is_selected_conflict: bool,
    all_events: &[CalendarEvent],
    cursor_visible: bool,
    hyperlinks: &mut HyperlinkRegistry,
) {
    if area.width < 20 || area.height < 3 {
        return;
    }

    // Clear strip with transparent base style
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    // Top separator line
    let border_style = Style::default().fg(theme::MOCHA_SURFACE1);
    for x in area.x..area.x + area.width {
        buf[(x, area.y)].set_symbol("─").set_style(border_style);
    }

    let content = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if content.height == 0 {
        return;
    }

    let show_left_panel = content.width >= 56;
    let left_w: u16 = if show_left_panel { 31 } else { 0 };

    if show_left_panel {
        let left_rect = Rect::new(content.x, content.y, left_w, content.height);
        let div_x = content.x + left_w;
        // Put junction on top border and vertical divider
        buf[(div_x, area.y)].set_symbol("┬").set_style(border_style);
        for y in content.y..content.y + content.height {
            buf[(div_x, y)].set_symbol("│").set_style(border_style);
        }

        if view.uses_day_events_bottom_strip() {
            render_selected_day_events(
                left_rect,
                buf,
                selected_date,
                day_events,
                selected_event,
                cursor_visible,
            );
        } else {
            render_mini_month(
                left_rect,
                buf,
                view,
                selected_date,
                seven_day_mode,
                all_events,
            );
        }

        let right_x = div_x + 1;
        let right_w = content.x + content.width - right_x;
        let right_rect = Rect::new(right_x, content.y, right_w, content.height);
        render_event_details(
            right_rect,
            buf,
            selected_date,
            selected_event,
            moving_event,
            is_selected_conflict,
            hyperlinks,
        );
    } else {
        render_event_details(
            content,
            buf,
            selected_date,
            selected_event,
            moving_event,
            is_selected_conflict,
            hyperlinks,
        );
    }
}

/// Compact 31-column Sunday-first Mini Month widget.
fn render_mini_month(
    area: Rect,
    buf: &mut Buffer,
    view: CalendarView,
    selected_date: NaiveDate,
    seven_day_mode: bool,
    all_events: &[CalendarEvent],
) {
    if area.width < 22 || area.height < 3 {
        return;
    }
    let today = now_local().date_naive();
    let year = selected_date.year();
    let month = selected_date.month();
    // Always Sunday-first (matching Year view)
    let weeks = month_grid_weeks(year, month, true);

    // Active view's highlighted visible day range
    let active_range: std::collections::HashSet<NaiveDate> = match view {
        CalendarView::Day | CalendarView::Week | CalendarView::FourDay => {
            visible_dates_for_grid(view, selected_date, seven_day_mode)
                .into_iter()
                .collect()
        }
        CalendarView::Schedule => {
            let start = start_of_week(selected_date, seven_day_mode);
            let len = if seven_day_mode { 7 } else { 5 };
            (0..len).map(|i| start + Duration::days(i)).collect()
        }
        _ => std::iter::once(selected_date).collect(),
    };

    // Precompute which dates in the visible mini-month have non-declined events.
    let mut busy_dates = std::collections::HashSet::new();
    if let (Some(first_w), Some(last_w)) = (weeks.first(), weeks.last()) {
        if let (Some(&lo), Some(&hi)) = (first_w.first(), last_w.last()) {
            for ev in all_events {
                if ev.event_type == "workingLocation" || ev.self_rsvp == RsvpStatus::Declined {
                    continue;
                }
                let mut d = lo;
                while d <= hi {
                    if ev.occurs_on_date(d) {
                        busy_dates.insert(d);
                    }
                    d += Duration::days(1);
                }
            }
        }
    }

    // Row 0: Month title
    let title = selected_date.format("%B %Y").to_string();
    let pad_l = usize::from(area.width).saturating_sub(title.width()) / 2;
    buf.set_line(
        area.x + pad_l as u16,
        area.y,
        &Line::from(Span::styled(
            title,
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        )),
        area.width.saturating_sub(pad_l as u16),
    );

    if area.height < 2 {
        return;
    }

    // Row 1: Sunday-first weekday headers
    let header_str = "  Su  Mo  Tu  We  Th  Fr  Sa";
    buf.set_line(
        area.x,
        area.y + 1,
        &Line::from(Span::styled(header_str, theme::muted_style())),
        area.width,
    );

    let max_week_rows = usize::from(area.height.saturating_sub(2));
    if max_week_rows == 0 {
        return;
    }

    // If height is tight (e.g. 4-5 rows for 6-week month), slice window around selected_date's week.
    let sel_week_idx = weeks
        .iter()
        .position(|w| w.contains(&selected_date))
        .unwrap_or(0);
    let start_week = if weeks.len() <= max_week_rows {
        0
    } else {
        sel_week_idx
            .saturating_sub(max_week_rows / 2)
            .min(weeks.len().saturating_sub(max_week_rows))
    };

    for (row_offset, week) in weeks
        .iter()
        .skip(start_week)
        .take(max_week_rows)
        .enumerate()
    {
        let y = area.y + 2 + row_offset as u16;
        let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
        for &d in week {
            let in_month = d.month() == month;
            let is_sel = d == selected_date;
            let is_today = d == today;
            let in_range = active_range.contains(&d);
            let has_ev = busy_dates.contains(&d);

            if is_sel {
                spans.push(Span::styled(
                    format!("[{:2}]", d.day()),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if is_today {
                let bg = if in_range {
                    theme::TINT_SELECTION_BG
                } else {
                    Color::Reset
                };
                spans.push(Span::styled(
                    format!("•{:2} ", d.day()),
                    Style::default()
                        .fg(theme::MOCHA_PEACH)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if !in_month {
                let bg = if in_range {
                    theme::TINT_SELECTION_BG
                } else {
                    Color::Reset
                };
                spans.push(Span::styled(
                    format!(" {:2} ", d.day()),
                    Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
                ));
            } else if in_range {
                spans.push(Span::styled(
                    format!(" {:2} ", d.day()),
                    Style::default()
                        .fg(theme::MOCHA_TEXT)
                        .bg(theme::TINT_SELECTION_BG)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if has_ev {
                spans.push(Span::styled(
                    format!(" {:2}", d.day()),
                    Style::default()
                        .fg(theme::MOCHA_TEXT)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    "·",
                    Style::default().fg(theme::MOCHA_SAPPHIRE),
                ));
            } else {
                spans.push(Span::styled(
                    format!(" {:2} ", d.day()),
                    theme::subtext_style(),
                ));
            }
        }
        buf.set_line(area.x, y, &Line::from(spans), area.width);
    }
}

/// Selected Day Events left strip (used in Month & Year views).
fn render_selected_day_events(
    area: Rect,
    buf: &mut Buffer,
    selected_date: NaiveDate,
    day_events: &[&CalendarEvent],
    selected_event: Option<&CalendarEvent>,
    cursor_visible: bool,
) {
    if area.width < 12 || area.height == 0 {
        return;
    }
    let header = format!(
        " {} ({})",
        selected_date.format("%a %b %-d"),
        day_events.len()
    );
    buf.set_line(
        area.x,
        area.y,
        &Line::from(Span::styled(
            truncate_display(&header, usize::from(area.width)),
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        )),
        area.width,
    );

    if day_events.is_empty() {
        if area.height >= 2 {
            buf.set_line(
                area.x + 1,
                area.y + 1,
                &Line::from(Span::styled("No events", theme::dim_style())),
                area.width.saturating_sub(1),
            );
        }
        return;
    }

    let sel_id = selected_event.map(|e| e.id.as_str());
    let sel_idx = sel_id
        .and_then(|id| day_events.iter().position(|e| e.id == id))
        .unwrap_or(0);
    let max_rows = usize::from(area.height.saturating_sub(1));
    let scroll = if sel_idx >= max_rows {
        sel_idx + 1 - max_rows
    } else {
        0
    };

    for (i, ev) in day_events.iter().skip(scroll).take(max_rows).enumerate() {
        let y = area.y + 1 + i as u16;
        let is_sel = sel_id == Some(ev.id.as_str());
        let bg = if is_sel {
            theme::MOCHA_SURFACE0
        } else {
            Color::Reset
        };
        if is_sel {
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_bg(bg);
            }
        }
        let (time_prefix, time_fg) = if ev.event_type == "outOfOffice" && ev.is_all_day_banner() {
            (format!("{} OOO ", icons::OOO), theme::MOCHA_MAROON)
        } else if ev.is_all_day_banner() {
            ("AllDay ".to_string(), theme::MOCHA_YELLOW)
        } else if let Some(s) = ev.start_local() {
            (s.format("%H:%M ").to_string(), theme::MOCHA_SUBTEXT0)
        } else {
            ("      ".to_string(), theme::MOCHA_SUBTEXT0)
        };
        let (rsvp_sym, rsvp_col) = match ev.self_rsvp {
            RsvpStatus::Accepted => (icons::CHECK, theme::MOCHA_GREEN),
            RsvpStatus::Tentative => (icons::QUESTION, theme::MOCHA_PEACH),
            RsvpStatus::Declined => (icons::CROSS, theme::MOCHA_OVERLAY0),
            RsvpStatus::NeedsAction => (icons::NEEDS_ACTION, theme::MOCHA_YELLOW),
        };
        let rsvp_prefix = format!("{rsvp_sym} ");
        let cursor_str = if is_sel && cursor_visible {
            "▶ "
        } else {
            "  "
        };
        let used_w = cursor_str.width() + time_prefix.width() + rsvp_prefix.width();
        let avail_title = usize::from(area.width).saturating_sub(used_w);
        let mut title_style = Style::default()
            .fg(if is_sel {
                theme::MOCHA_BLUE
            } else {
                theme::MOCHA_TEXT
            })
            .bg(bg);
        if is_sel {
            title_style = title_style.add_modifier(Modifier::BOLD);
        }
        if ev.self_rsvp == RsvpStatus::Declined {
            title_style = Style::default()
                .fg(theme::MOCHA_OVERLAY0)
                .bg(bg)
                .add_modifier(Modifier::CROSSED_OUT);
        }
        let line = Line::from(vec![
            Span::styled(cursor_str, Style::default().fg(theme::MOCHA_BLUE).bg(bg)),
            Span::styled(time_prefix, Style::default().fg(time_fg).bg(bg)),
            Span::styled(rsvp_prefix, Style::default().fg(rsvp_col).bg(bg)),
            Span::styled(truncate_display(&ev.summary, avail_title), title_style),
        ]);
        buf.set_line(area.x, y, &line, area.width);
    }
}

/// Right-hand Event Details inspector (responsive 2-column >= 90 cols, stacked < 90 cols).
#[allow(clippy::too_many_arguments)]
fn render_event_details(
    area: Rect,
    buf: &mut Buffer,
    selected_date: NaiveDate,
    selected_event: Option<&CalendarEvent>,
    moving_event: Option<&CalendarEvent>,
    is_conflict: bool,
    hyperlinks: &mut HyperlinkRegistry,
) {
    if area.width < 12 || area.height == 0 {
        return;
    }

    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    if inner.width < 8 {
        return;
    }

    let is_moving = moving_event.is_some();
    let display_ev = moving_event.or(selected_event);
    let Some(ev) = display_ev else {
        buf.set_line(
            inner.x,
            inner.y,
            &Line::from(Span::styled(
                selected_date.format("%A, %B %-d, %Y").to_string(),
                theme::heading_style(),
            )),
            inner.width,
        );
        if inner.height >= 2 {
            buf.set_line(
                inner.x,
                inner.y + 1,
                &Line::from(Span::styled(
                    "No event selected — use h/l to switch days or j/k to browse events.",
                    theme::dim_style(),
                )),
                inner.width,
            );
        }
        return;
    };

    let primary_lines =
        build_primary_inspector_lines(ev, !is_moving && is_conflict, is_moving, hyperlinks);
    let secondary_lines = build_secondary_inspector_lines(ev);

    if inner.width >= 90 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(inner);

        let left_w = cols[0].width.saturating_sub(1);
        for (i, line) in primary_lines
            .iter()
            .take(usize::from(cols[0].height))
            .enumerate()
        {
            buf.set_line(cols[0].x, cols[0].y + i as u16, line, left_w);
        }

        // Subtle vertical divider between inspector columns
        let div_x = cols[1].x;
        let div_style = Style::default().fg(theme::MOCHA_SURFACE0);
        for y in cols[1].y..cols[1].y + cols[1].height {
            buf[(div_x, y)].set_symbol("│").set_style(div_style);
        }

        let right_x = cols[1].x + 2;
        let right_w = cols[1].width.saturating_sub(2);
        for (i, line) in secondary_lines
            .iter()
            .take(usize::from(cols[1].height))
            .enumerate()
        {
            buf.set_line(right_x, cols[1].y + i as u16, line, right_w);
        }
    } else {
        let mut combined = primary_lines;
        combined.extend(secondary_lines);
        for (i, line) in combined.iter().take(usize::from(inner.height)).enumerate() {
            buf.set_line(inner.x, inner.y + i as u16, line, inner.width);
        }
    }
}

fn build_primary_inspector_lines(
    ev: &CalendarEvent,
    is_conflict: bool,
    is_moving: bool,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    // Line 1: Title + badges (or Moving Event indicator)
    let mut title_spans = Vec::new();
    if is_moving {
        title_spans.push(Span::styled(
            "⇄ Moving Event  ",
            Style::default()
                .fg(theme::MOCHA_GREEN)
                .add_modifier(Modifier::BOLD),
        ));
    }
    match ev.event_type.as_str() {
        "focusTime" => title_spans.push(Span::styled(
            format!("{} ", icons::FOCUS),
            Style::default().fg(theme::MOCHA_TEAL),
        )),
        "outOfOffice" => title_spans.push(Span::styled(
            format!("{} ", icons::OOO),
            Style::default().fg(theme::MOCHA_MAROON),
        )),
        "workingLocation" => {
            if let Some(ref wl) = ev.work_location {
                title_spans.push(Span::styled(
                    format!("{} ", wl.badge_text()),
                    Style::default().fg(theme::MOCHA_TEAL),
                ));
            }
        }
        _ => {}
    }
    let mut title_style = Style::default()
        .fg(theme::MOCHA_TEXT)
        .add_modifier(Modifier::BOLD);
    if ev.self_rsvp == RsvpStatus::Declined {
        title_style = Style::default()
            .fg(theme::MOCHA_OVERLAY0)
            .add_modifier(Modifier::CROSSED_OUT);
    }
    title_spans.push(Span::styled(ev.summary.clone(), title_style));
    if is_conflict {
        title_spans.push(Span::styled(
            format!("  {} Conflict", icons::WARN),
            Style::default()
                .fg(theme::MOCHA_RED)
                .add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(title_spans));

    // Line 2: Time + secondary TZ + recurrence
    let mut time_spans = vec![
        Span::styled(
            format!("{} ", icons::CLOCK),
            Style::default().fg(theme::MOCHA_BLUE),
        ),
        Span::styled(ev.time_range_display(), theme::text_style()),
    ];
    if let Some(sec) = ev.secondary_time_range_display() {
        time_spans.push(Span::styled(
            format!("  ({sec})"),
            Style::default().fg(theme::MOCHA_PEACH),
        ));
    }
    if ev.is_recurring() {
        let rec =
            format_rrule_human(&ev.recurrence_rules).unwrap_or_else(|| "Recurring".to_string());
        time_spans.push(Span::styled(
            format!("  {} {rec}", icons::RECURRING),
            Style::default().fg(theme::MOCHA_MAUVE),
        ));
    }
    lines.push(Line::from(time_spans));

    // Line 3: Meet OSC 8 link + [J Join · O Links]
    if let Some(ref url) = ev.hangout_link {
        let label = ev.short_meet_label().unwrap_or_else(|| url.clone());
        let tag = hyperlinks.register(url.clone());
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::MEET),
                Style::default().fg(theme::MOCHA_GREEN),
            ),
            Span::styled(label, theme::link_style().underline_color(tag)),
            Span::styled("  [J Join · O Links]", theme::muted_style()),
        ]));
    } else if let Some(ref html) = ev.html_link {
        let tag = hyperlinks.register(html.clone());
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::LINK),
                Style::default().fg(theme::MOCHA_SAPPHIRE),
            ),
            Span::styled(
                "Google Calendar ↗",
                theme::link_style().underline_color(tag),
            ),
            Span::styled("  [O Open]", theme::muted_style()),
        ]));
    }

    // Line 4: Location with Google Maps OSC 8 link + [M Map]
    if let Some((loc, maps_url)) = ev.primary_location_maps_link() {
        let tag = hyperlinks.register(maps_url);
        let extra_rooms = ev.all_locations();
        let mut loc_spans = vec![
            Span::styled(
                format!("{} ", icons::PIN),
                Style::default().fg(theme::MOCHA_PEACH),
            ),
            Span::styled(loc, theme::link_style().underline_color(tag)),
        ];
        if extra_rooms.len() > 1 {
            loc_spans.push(Span::styled(
                format!(" (+{})", extra_rooms.len() - 1),
                theme::muted_style(),
            ));
        }
        loc_spans.push(Span::styled("  [M Map]", theme::muted_style()));
        lines.push(Line::from(loc_spans));
    }

    // Line 5: Attachments OSC 8 links
    let atts = ev.all_attachments();
    if !atts.is_empty() {
        let mut att_spans = vec![Span::styled(
            format!("{} ", icons::NOTES),
            Style::default().fg(theme::MOCHA_SKY),
        )];
        for (i, att) in atts.iter().take(3).enumerate() {
            if i > 0 {
                att_spans.push(Span::styled(" · ", theme::dim_style()));
            }
            let tag = hyperlinks.register(att.file_url.clone());
            att_spans.push(Span::styled(
                truncate_display(&att.title, 26),
                theme::link_style().underline_color(tag),
            ));
        }
        if atts.len() > 3 {
            att_spans.push(Span::styled(
                format!(" +{}", atts.len() - 3),
                theme::muted_style(),
            ));
        }
        lines.push(Line::from(att_spans));
    }

    // Line 6: OOO auto-decline pill OR RSVP pills
    if ev.event_type == "outOfOffice" {
        let mode_label = ev
            .ooo_decline_mode
            .map(|m| m.label())
            .unwrap_or("Out of Office");
        lines.push(Line::from(vec![
            Span::styled("OOO: ", theme::muted_style()),
            Span::styled(
                format!(" {mode_label} "),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_MAROON)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    } else if ev.event_type != "workingLocation" {
        let mut rsvp_spans = vec![Span::styled("RSVP: ", theme::muted_style())];
        let options = [
            (
                RsvpStatus::Accepted,
                icons::CHECK,
                "Yes",
                "y",
                theme::MOCHA_GREEN,
            ),
            (
                RsvpStatus::Tentative,
                icons::QUESTION,
                "Maybe",
                "m",
                theme::MOCHA_YELLOW,
            ),
            (
                RsvpStatus::Declined,
                icons::CROSS,
                "No",
                "n",
                theme::MOCHA_RED,
            ),
        ];
        for (idx, (status, icon, label, key, active_fg)) in options.iter().enumerate() {
            if idx > 0 {
                rsvp_spans.push(Span::raw(" "));
            }
            if ev.self_rsvp == *status {
                rsvp_spans.push(Span::styled(
                    icons::PILL_LEFT,
                    Style::default().fg(theme::TINT_SELECTION_BG),
                ));
                rsvp_spans.push(Span::styled(
                    format!("{icon} {label} ({key})"),
                    Style::default()
                        .fg(*active_fg)
                        .bg(theme::TINT_SELECTION_BG)
                        .add_modifier(Modifier::BOLD),
                ));
                rsvp_spans.push(Span::styled(
                    icons::PILL_RIGHT,
                    Style::default().fg(theme::TINT_SELECTION_BG),
                ));
            } else {
                rsvp_spans.push(Span::styled(
                    format!("[{label} ({key})]"),
                    Style::default().fg(theme::MOCHA_OVERLAY1),
                ));
            }
        }
        if ev.self_rsvp == RsvpStatus::NeedsAction {
            rsvp_spans.push(Span::raw(" "));
            rsvp_spans.push(Span::styled(
                " Pending ",
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(rsvp_spans));
    }

    lines
}

fn build_secondary_inspector_lines(ev: &CalendarEvent) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    if let Some(ref org) = ev.organizer_email {
        lines.push(Line::from(vec![
            Span::styled("Organizer: ", theme::muted_style()),
            Span::styled(org.clone(), theme::subtext_style()),
        ]));
    }

    if let Some(summary) = ev.attendee_acceptance_summary() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::USERS),
                Style::default().fg(theme::MOCHA_LAVENDER),
            ),
            Span::styled(summary, theme::text_style()),
        ]));

        // Compact inline guest list preview
        let mut guest_spans = Vec::new();
        for (i, att) in ev.attendees.iter().take(6).enumerate() {
            if i > 0 {
                guest_spans.push(Span::styled(", ", theme::dim_style()));
            }
            let (sym, col) = match att.response_status {
                RsvpStatus::Accepted => (icons::CHECK, theme::MOCHA_GREEN),
                RsvpStatus::Declined => (icons::CROSS, theme::MOCHA_RED),
                RsvpStatus::Tentative => (icons::QUESTION, theme::MOCHA_PEACH),
                RsvpStatus::NeedsAction => (icons::NEEDS_ACTION, theme::MOCHA_YELLOW),
            };
            guest_spans.push(Span::styled(sym.to_string(), Style::default().fg(col)));
            guest_spans.push(Span::styled(att.short_name(), theme::subtext_style()));
        }
        if ev.attendees.len() > 6 {
            guest_spans.push(Span::styled(
                format!(" +{}", ev.attendees.len() - 6),
                theme::dim_style(),
            ));
        }
        lines.push(Line::from(guest_spans));
    }

    if let Some(ref desc) = ev.description {
        for raw_line in desc.lines().take(5) {
            let trimmed = raw_line.trim();
            if !trimmed.is_empty() {
                lines.push(Line::from(Span::styled(
                    trimmed.to_string(),
                    theme::subtext_style(),
                )));
            }
        }
    } else if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "Press Enter or o for full details.",
            theme::dim_style(),
        )));
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::set_active_tz;

    #[test]
    fn inspector_shows_moving_event_even_when_selected_event_is_none() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let moving = CalendarEvent {
            id: "mv1".to_string(),
            ical_uid: None,
            summary: "API v3 Architecture Review".to_string(),
            description: Some("Discuss sync cursors".to_string()),
            location: Some("400 Market St".to_string()),
            start_rfc3339: Some("2026-12-21T11:00:00-08:00".to_string()),
            end_rfc3339: Some("2026-12-21T12:00:00-08:00".to_string()),
            start_date: None,
            end_date: None,
            all_day: false,
            event_type: "default".to_string(),
            work_location: None,
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: None,
            recurrence_rules: Vec::new(),
            hangout_link: None,
            html_link: None,
            self_rsvp: RsvpStatus::Accepted,
            is_organizer: true,
            organizer_email: Some("alex.chen@example.com".to_string()),
            attendees: Vec::new(),
            conference_rooms: Vec::new(),
            conference_room_emails: Vec::new(),
            attachments: Vec::new(),
            html_links: Vec::new(),
            color_id: None,
            visibility: None,
            guests_can_modify: true,
            transparency: None,
        };

        let area = Rect::new(0, 0, 120, 9);
        let mut buf = Buffer::empty(area);
        let mut hyperlinks = HyperlinkRegistry::new();
        let future_date = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();

        render_bottom_inspector(
            area,
            &mut buf,
            CalendarView::Week,
            future_date,
            false,
            &[],
            None,
            Some(&moving),
            false,
            &[],
            true,
            &mut hyperlinks,
        );

        let rendered: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            rendered.contains("Moving Event"),
            "expected Moving Event header in inspector:\n{rendered}"
        );
        assert!(
            rendered.contains("API v3 Architecture Review"),
            "expected moving event title in inspector:\n{rendered}"
        );
        assert!(
            !rendered.contains("No event selected"),
            "must not show No event selected while Move Mode is active"
        );
    }
}
