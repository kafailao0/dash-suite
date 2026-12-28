//! Top header bar, optional alert banner, bottom status/search bar, and keybinding bar.

use chrono::{Datelike, Duration, NaiveDate};
use dash_ui::footer::Toast;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::config::icons;
use crate::models::{
    active_tz_badge, secondary_tz_badge, start_of_week, CalendarView, WorkLocationType,
};

/// Render slice 1: Top Header Bar (`Length(1)`).
///
/// Layout:
/// - Left: `󰃭 cal-dash` (+ `OFFLINE` pill if offline)
/// - Center: `◀  <range_str>  ▶ [<view_detail> [v]]`
/// - Right: TZ pill `[z]` + optional `· +<sec> [Z]`, today's WorkLoc badge, sync spinner / `synced: Ns/Nm ago`
#[allow(clippy::too_many_arguments)]
pub fn render_top_header(
    area: Rect,
    buf: &mut Buffer,
    view: CalendarView,
    selected_date: NaiveDate,
    seven_day_mode: bool,
    rows_per_hour: u16,
    schedule_cozy: bool,
    today_work_location: Option<&WorkLocationType>,
    syncing: bool,
    spinner_tick: usize,
    last_synced_label: Option<&str>,
    offline: bool,
) {
    if area.width < 12 || area.height == 0 {
        return;
    }
    let y = area.y;
    for x in area.x..area.x + area.width {
        buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
    }

    // Left brand
    let mut left_spans = vec![
        Span::styled(
            format!(" {} ", icons::CALENDAR),
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "cal-dash",
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if offline {
        left_spans.push(Span::styled(
            " OFFLINE",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let left_line = Line::from(left_spans);
    let left_w = left_line.width() as u16;
    buf.set_line(area.x, y, &left_line, area.width);

    // Right status: TZ pill [z], optional +sec [Z], today WorkLoc, sync status
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    let tz_badge = active_tz_badge();
    right_spans.push(Span::styled(
        tz_badge,
        Style::default()
            .fg(theme::MOCHA_SAPPHIRE)
            .add_modifier(Modifier::BOLD),
    ));
    right_spans.push(Span::styled(
        " [z]",
        Style::default().fg(theme::MOCHA_OVERLAY1),
    ));

    if let Some(sec) = secondary_tz_badge() {
        right_spans.push(Span::styled(" · ", theme::dim_style()));
        right_spans.push(Span::styled(
            format!("+{sec}"),
            Style::default()
                .fg(theme::MOCHA_SAPPHIRE)
                .add_modifier(Modifier::BOLD),
        ));
        right_spans.push(Span::styled(
            " [Z]",
            Style::default().fg(theme::MOCHA_OVERLAY1),
        ));
    }

    if let Some(wl) = today_work_location {
        right_spans.push(Span::styled(" · ", theme::dim_style()));
        right_spans.push(Span::styled(
            wl.badge_text(),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if syncing {
        right_spans.push(Span::styled(" · ", theme::dim_style()));
        right_spans.push(Span::styled(
            format!("{} syncing", icons::spinner_frame(spinner_tick)),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    } else if let Some(synced) = last_synced_label {
        right_spans.push(Span::styled(" · ", theme::dim_style()));
        right_spans.push(Span::styled(
            format!("synced: {synced}"),
            theme::dim_style(),
        ));
    }
    right_spans.push(Span::raw(" "));

    let right_line = Line::from(right_spans);
    let right_w = right_line.width() as u16;
    let right_x = if area.width > left_w + right_w + 2 {
        area.x + area.width - right_w
    } else {
        area.x + area.width
    };
    if right_x < area.x + area.width {
        buf.set_line(right_x, y, &right_line, area.x + area.width - right_x);
    }

    // Center navigation pill: ◀  <range_str>  ▶  [<view_detail> [v]]
    let range_str = format_header_range(view, selected_date, seven_day_mode);
    let zoom_suffix = match rows_per_hour {
        2 => " · Compact",
        6 => " · Expanded",
        _ => "",
    };
    let view_detail: String = match view {
        CalendarView::Week => format!(
            "Week · {}{zoom_suffix}",
            if seven_day_mode { "7-Day" } else { "5-Day" }
        ),
        CalendarView::Month => {
            if seven_day_mode {
                "Month · 7-Day".to_string()
            } else {
                "Month · 5-Day".to_string()
            }
        }
        CalendarView::Day => format!("Day{zoom_suffix}"),
        CalendarView::FourDay => format!("4-Day{zoom_suffix}"),
        CalendarView::Schedule => {
            if schedule_cozy {
                "Schedule · Cozy".to_string()
            } else {
                "Schedule · Compact".to_string()
            }
        }
        CalendarView::Year => "Year".to_string(),
    };

    let nav_arrow_style = Style::default()
        .fg(theme::MOCHA_BLUE)
        .add_modifier(Modifier::BOLD);
    let center_line = Line::from(vec![
        Span::styled("◀ ", nav_arrow_style),
        Span::styled(icons::PILL_LEFT, Style::default().fg(theme::MOCHA_BLUE)),
        Span::styled(
            format!(" {range_str} "),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(icons::PILL_RIGHT, Style::default().fg(theme::MOCHA_BLUE)),
        Span::styled(" ▶  ", nav_arrow_style),
        Span::styled("[", theme::dim_style()),
        Span::styled(view_detail, Style::default().fg(theme::MOCHA_SUBTEXT1)),
        Span::styled(" ", theme::dim_style()),
        Span::styled(
            "[v]",
            Style::default()
                .fg(theme::MOCHA_PEACH)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("]", theme::dim_style()),
    ]);

    let center_w = center_line.width() as u16;
    let avail_start = area.x + left_w + 1;
    let avail_end = right_x.saturating_sub(1);
    if avail_end > avail_start {
        let avail_w = avail_end - avail_start;
        let ideal_x = area.x + area.width.saturating_sub(center_w) / 2;
        let cx = ideal_x
            .max(avail_start)
            .min(avail_end.saturating_sub(center_w.min(avail_w)));
        buf.set_line(cx, y, &center_line, avail_end.saturating_sub(cx));
    }
}

pub fn format_header_range(
    view: CalendarView,
    selected_date: NaiveDate,
    seven_day_mode: bool,
) -> String {
    match view {
        CalendarView::Day => selected_date.format("%a, %b %-d, %Y").to_string(),
        CalendarView::Week => {
            let start = start_of_week(selected_date, seven_day_mode);
            let span_days = if seven_day_mode { 6 } else { 4 };
            let end = start + Duration::days(span_days);
            let iso_ref = start + Duration::days(if seven_day_mode { 4 } else { 3 });
            let iso_w = iso_ref.iso_week().week();
            let base = if start.year() == end.year() && start.month() == end.month() {
                format!(
                    "{}–{}, {}",
                    start.format("%b %-d"),
                    end.format("%-d"),
                    end.format("%Y")
                )
            } else if start.year() == end.year() {
                format!(
                    "{} – {}, {}",
                    start.format("%b %-d"),
                    end.format("%b %-d"),
                    end.format("%Y")
                )
            } else {
                format!(
                    "{} – {}",
                    start.format("%b %-d, %Y"),
                    end.format("%b %-d, %Y")
                )
            };
            format!("{base} (W{iso_w:02})")
        }
        CalendarView::FourDay => {
            let start = selected_date;
            let end = start + Duration::days(3);
            if start.year() == end.year() && start.month() == end.month() {
                format!(
                    "{}–{}, {}",
                    start.format("%b %-d"),
                    end.format("%-d"),
                    end.format("%Y")
                )
            } else {
                format!(
                    "{} – {}, {}",
                    start.format("%b %-d"),
                    end.format("%b %-d"),
                    end.format("%Y")
                )
            }
        }
        CalendarView::Month => selected_date.format("%B %Y").to_string(),
        CalendarView::Year => selected_date.format("%Y").to_string(),
        CalendarView::Schedule => format!("Agenda from {}", selected_date.format("%b %-d, %Y")),
    }
}

/// Render slice 2 (optional): Meeting Alert Banner hook (`Length(1)` when active).
pub fn render_alert_banner(area: Rect, buf: &mut Buffer, text: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let style = Style::default()
        .fg(theme::MOCHA_CRUST)
        .bg(theme::MOCHA_YELLOW)
        .add_modifier(Modifier::BOLD);
    for x in area.x..area.x + area.width {
        buf[(x, area.y)].set_symbol(" ").set_style(style);
    }
    let line = Line::from(Span::styled(format!(" {} {text}", icons::BELL), style));
    buf.set_line(area.x, area.y, &line, area.width);
}

/// Summary metrics shown in the default status bar.
pub struct StatusSummary<'a> {
    pub today_count: usize,
    pub week_count: usize,
    pub needs_rsvp_count: usize,
    pub conflicts_today: usize,
    pub next_meeting_text: Option<String>,
    pub search_active: bool,
    pub search_query: &'a str,
    pub search_match_count: usize,
    pub move_status: Option<String>,
    pub syncing: bool,
    pub spinner_tick: usize,
    pub toast: Option<&'a Toast>,
    pub show_declined: bool,
}

/// Render slice 5: Status / Search Bar (`Length(1)`).
pub fn render_status_bar(area: Rect, buf: &mut Buffer, summary: &StatusSummary<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let y = area.y;
    for x in area.x..area.x + area.width {
        buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
    }

    if let Some(ref move_text) = summary.move_status {
        let line = Line::from(Span::styled(
            format!(" {} {move_text}", icons::BOLT),
            Style::default()
                .fg(theme::MOCHA_GREEN)
                .add_modifier(Modifier::BOLD),
        ));
        buf.set_line(area.x, y, &line, area.width);
        return;
    }

    if summary.search_active {
        let line = Line::from(vec![
            Span::styled(
                format!(" {} /", icons::SEARCH),
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(summary.search_query, theme::text_style()),
            Span::styled("▏", Style::default().fg(theme::MOCHA_BLUE)),
            Span::styled(
                format!(
                    "  ({} matches · Enter keep · Esc clear)",
                    summary.search_match_count
                ),
                theme::muted_style(),
            ),
        ]);
        buf.set_line(area.x, y, &line, area.width);
        return;
    }

    if summary.syncing {
        let mut spans = vec![Span::styled(
            format!(
                " {} Syncing calendar…",
                icons::spinner_frame(summary.spinner_tick)
            ),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        )];
        if !summary.search_query.is_empty() {
            spans.push(Span::styled(
                format!("  ·  filter: \"{}\"", summary.search_query),
                Style::default().fg(theme::MOCHA_YELLOW),
            ));
        }
        buf.set_line(area.x, y, &Line::from(spans), area.width);
        return;
    }

    if let Some(toast) = summary.toast {
        let line = Line::from(Span::styled(
            format!(" {}", toast.formatted_message()),
            toast.style(),
        ));
        buf.set_line(area.x, y, &line, area.width);
        return;
    }

    // Default summary bar
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::styled(
        format!(
            " Today: {}  ·  Week: {}",
            summary.today_count, summary.week_count
        ),
        theme::subtext_style(),
    ));

    if !summary.search_query.is_empty() {
        spans.push(Span::styled("  ·  ", theme::dim_style()));
        spans.push(Span::styled(
            format!(
                "{} \"{}\" ({})",
                icons::SEARCH,
                summary.search_query,
                summary.search_match_count
            ),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if summary.needs_rsvp_count > 0 {
        spans.push(Span::styled("  ·  ", theme::dim_style()));
        spans.push(Span::styled(
            format!("! {} need RSVP (Tab)", summary.needs_rsvp_count),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if summary.conflicts_today > 0 {
        spans.push(Span::styled("  ·  ", theme::dim_style()));
        let noun = if summary.conflicts_today == 1 {
            "conflict"
        } else {
            "conflicts"
        };
        spans.push(Span::styled(
            format!("{} {} {noun} today", icons::WARN, summary.conflicts_today),
            Style::default()
                .fg(theme::MOCHA_RED)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if !summary.show_declined {
        spans.push(Span::styled("  ·  ", theme::dim_style()));
        spans.push(Span::styled("declined hidden", theme::dim_style()));
    }

    if let Some(ref next) = summary.next_meeting_text {
        spans.push(Span::styled("  ·  ", theme::dim_style()));
        spans.push(Span::styled(
            format!("next: {next}"),
            Style::default().fg(theme::MOCHA_TEAL),
        ));
    }

    buf.set_line(area.x, y, &Line::from(spans), area.width);
}

/// Active floating modal context used to render accurate keybinding hints in the bottom bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveModalBarHint {
    MoveConfirm,
    EventForm,
    RecurringRsvp,
    WorkLocation,
    QuickCommandPreview,
    QuickCommandInput,
    Timezone { is_secondary: bool },
    ViewPicker,
    MeetingStartAlert,
    EventDetailsPopup,
    DeleteConfirm,
    RecurringScope,
    LinkPicker,
}

/// Render slice 6: Context-sensitive Bottom Keybinding Bar (`Length(1)`).
#[allow(clippy::too_many_arguments)]
pub fn render_keybinding_bar(
    area: Rect,
    buf: &mut Buffer,
    view: CalendarView,
    has_selected_event: bool,
    has_meet: bool,
    has_map: bool,
    search_active: bool,
    has_filter: bool,
    in_move_mode: bool,
    active_modal: Option<ActiveModalBarHint>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let y = area.y;
    for x in area.x..area.x + area.width {
        buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
    }

    let mut hints: Vec<(&str, &str)> = Vec::new();
    if let Some(modal) = active_modal {
        match modal {
            ActiveModalBarHint::MoveConfirm => {
                hints.push(("y/Enter", "Move & Notify"));
                hints.push(("s", "Silently"));
                hints.push(("n/Esc", "Cancel"));
            }
            ActiveModalBarHint::EventForm => {
                hints.push(("Enter/Ctrl-s", "Save"));
                hints.push(("Tab/↑/↓", "Field"));
                hints.push(("Ctrl-o", "OOO"));
                hints.push(("Ctrl-v", "$EDITOR"));
                hints.push(("Esc×2", "Cancel"));
            }
            ActiveModalBarHint::RecurringRsvp => {
                hints.push(("Enter", "Confirm"));
                hints.push(("Tab", "Scope/Note"));
                hints.push(("y/m/n", "Status"));
                hints.push(("t/f/a", "Scope"));
                hints.push(("Esc", "Cancel"));
            }
            ActiveModalBarHint::WorkLocation => {
                hints.push(("h", "Home"));
                hints.push(("o/c", "Office/Custom"));
                hints.push(("Tab", "Label"));
                hints.push(("Enter", "Save"));
                hints.push(("Esc", "Cancel"));
            }
            ActiveModalBarHint::QuickCommandPreview => {
                hints.push(("y/Enter", "Apply & Notify"));
                hints.push(("s", "Silently"));
                hints.push(("Space", "Toggle"));
                hints.push(("Ctrl-e", "EventForm"));
                hints.push(("Esc", "Edit"));
            }
            ActiveModalBarHint::QuickCommandInput => {
                hints.push(("Enter", "Plan (agy)"));
                hints.push(("@", "Mention"));
                hints.push(("Tab", "Complete"));
                hints.push(("Esc", "Cancel"));
            }
            ActiveModalBarHint::Timezone { is_secondary } => {
                hints.push(("Enter", "Apply"));
                hints.push(("j/k", "Select"));
                hints.push(("/", "Filter"));
                if is_secondary {
                    hints.push(("c", "Clear 2nd"));
                } else {
                    hints.push(("g", "Google TZ"));
                }
                hints.push(("Esc", "Close"));
            }
            ActiveModalBarHint::ViewPicker => {
                hints.push(("d/w/m/y/s/f", "View"));
                hints.push(("Enter", "Apply"));
                hints.push(("Esc/v", "Close"));
            }
            ActiveModalBarHint::MeetingStartAlert => {
                hints.push(("y/Enter", "Join"));
                hints.push(("s", "Snooze 5m"));
                hints.push(("m", "Maybe"));
                hints.push(("n", "Decline"));
                hints.push(("r", "Scope"));
                hints.push(("M", "Map"));
                hints.push(("O", "Links"));
                hints.push(("Esc/x", "Dismiss"));
            }
            ActiveModalBarHint::EventDetailsPopup => {
                hints.push(("j/k", "Scroll"));
                hints.push(("J", "Meet"));
                hints.push(("M", "Map"));
                hints.push(("O", "Links"));
                hints.push(("y/m/n/r", "RSVP"));
                hints.push(("e", "Edit"));
                hints.push(("f", "Move"));
                hints.push(("Esc/o", "Close"));
            }
            ActiveModalBarHint::DeleteConfirm => {
                hints.push(("y/Enter", "Delete"));
                hints.push(("s", "Silently"));
                hints.push(("n/Esc", "Cancel"));
            }
            ActiveModalBarHint::RecurringScope => {
                hints.push(("t", "This event"));
                hints.push(("a", "All events"));
                hints.push(("Enter", "Confirm"));
                hints.push(("Esc", "Cancel"));
            }
            ActiveModalBarHint::LinkPicker => {
                hints.push(("Enter", "Open"));
                hints.push(("t", "New tab"));
                hints.push(("b", "Browser"));
                hints.push(("y", "Copy"));
                hints.push(("Esc", "Close"));
            }
        }
    } else if in_move_mode {
        hints.push(("1-9", "Pick slot"));
        hints.push(("Enter", "Move here"));
        hints.push(("j/k/h/l", "Navigate"));
        hints.push(("</>", "Week"));
        hints.push(("i", "My cal only"));
        hints.push(("w", "All hours"));
        hints.push(("W", "5d/7d"));
        hints.push(("Esc/f", "Cancel"));
    } else if search_active {
        hints.push(("Enter", "Keep filter"));
        hints.push(("Esc", "Clear & exit"));
    } else {
        match view {
            CalendarView::Month => {
                hints.push(("h/l/j/k", "Day"));
                hints.push(("[/]", "Event"));
                hints.push(("Enter", "Day view"));
                hints.push(("o", "Details"));
                hints.push(("W", "5d/7d"));
            }
            CalendarView::Year => {
                hints.push(("h/l/j/k", "Day"));
                hints.push(("{/}", "Month"));
                hints.push(("</>", "Year"));
                hints.push(("[/]", "Event"));
                hints.push(("Enter", "Month view"));
                hints.push(("o", "Details"));
            }
            CalendarView::Schedule => {
                hints.push(("j/k", "Event"));
                hints.push(("h/l", "Day"));
                hints.push(("</>", "Month"));
                hints.push(("+/-", "Cozy/Compact"));
                if has_selected_event {
                    hints.push(("Enter", "Details"));
                }
            }
            _ => {
                hints.push(("h/l", "Day"));
                hints.push(("j/k", "Event"));
                hints.push(("</>", "Period"));
                if view == CalendarView::Week {
                    hints.push(("W", "5d/7d"));
                }
                hints.push(("+/-", "Zoom"));
                if has_selected_event {
                    hints.push(("Enter", "Details"));
                }
            }
        }
        hints.push(("t", "Today"));
        hints.push(("q", "AI Cmd"));
        hints.push(("v", "View"));
        hints.push(("a/e/d", "Add/Edit/Del"));
        hints.push(("y/m/n", "RSVP"));
        hints.push(("f", "Move"));
        hints.push(("O", "Links"));
        hints.push(("w", "Loc"));
        hints.push(("z/Z", "TZ"));
        if has_meet {
            hints.push(("J", "Meet"));
        }
        if has_map {
            hints.push(("M", "Map"));
        }
        hints.push(("D", "Declined"));
        hints.push(("Tab", "RSVP"));
        if has_filter {
            hints.push(("Esc", "Clear filter"));
        } else {
            hints.push(("/", "Search"));
        }
        hints.push(("R", "Sync"));
    }

    let key_style = Style::default()
        .fg(theme::MOCHA_BLUE)
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(theme::MOCHA_SUBTEXT1);

    let help_key = "?";
    let help_label = "Help";
    let help_w = help_key.width() + 1 + help_label.width() + 1;
    let total_w = usize::from(area.width);
    let max_left = total_w.saturating_sub(help_w + 2);

    let mut spans: Vec<Span<'_>> = vec![Span::raw(" ")];
    let mut used = 1usize;
    for (idx, (k, l)) in hints.iter().enumerate() {
        let sep = if idx == 0 { 0 } else { 2 };
        let entry_w = k.width() + 1 + l.width();
        if used + sep + entry_w > max_left {
            break;
        }
        if idx > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(*k, key_style));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(*l, label_style));
        used += sep + entry_w;
    }

    buf.set_line(area.x, y, &Line::from(spans), area.width);

    if total_w >= help_w {
        let hx = area.x + area.width - help_w as u16;
        let help_line = Line::from(vec![
            Span::styled(help_key, key_style),
            Span::raw(" "),
            Span::styled(help_label, label_style),
            Span::raw(" "),
        ]);
        buf.set_line(hx, y, &help_line, help_w as u16);
    }
}

/// Truncate a string cleanly to `max_w` terminal display columns with ellipsis.
pub fn truncate_display(s: &str, max_w: usize) -> String {
    if s.width() <= max_w {
        return s.to_string();
    }
    if max_w == 0 {
        return String::new();
    }
    if max_w == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let limit = max_w - 1;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > limit {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}
