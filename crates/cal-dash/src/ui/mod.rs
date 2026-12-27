//! Top-level 6-slice UI layout and module exports for `cal-dash`.

pub mod login;
pub mod modals;
pub mod sidebar;
pub mod status_bar;
pub mod week_grid;

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use dash_ui::footer::Toast;
use dash_ui::modals::{ExitModal, HelpModal};
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::models::{CalendarEvent, CalendarView, WorkLocationType, WorkingHoursSchedule};
use crate::ui::login::LoginModal;
use crate::ui::modals::{ApiErrorModal, EventDetailsPopup, ViewPickerModal};
use crate::ui::sidebar::render_bottom_inspector;
use crate::ui::status_bar::{
    render_alert_banner, render_keybinding_bar, render_status_bar, render_top_header, StatusSummary,
};
use crate::ui::week_grid::{render_week_grid, WeekGridProps};

/// Snapshot of state required to render one frame of `cal-dash`.
pub struct RenderContext<'a> {
    pub view: CalendarView,
    pub selected_date: NaiveDate,
    pub seven_day_mode: bool,
    pub show_declined: bool,
    pub rows_per_hour: u16,
    pub scroll_row: u16,
    pub visible_events: &'a [&'a CalendarEvent],
    pub all_events: &'a [CalendarEvent],
    pub day_events: &'a [&'a CalendarEvent],
    pub selected_event: Option<&'a CalendarEvent>,
    pub working_hours: &'a WorkingHoursSchedule,
    pub conflicting_by_date: &'a HashMap<NaiveDate, HashSet<String>>,
    pub today_work_location: Option<&'a WorkLocationType>,
    pub alert_banner: Option<&'a str>,
    pub syncing: bool,
    pub spinner_tick: usize,
    pub last_synced_label: Option<&'a str>,
    pub offline: bool,
    pub today_count: usize,
    pub week_count: usize,
    pub needs_rsvp_count: usize,
    pub conflicts_today: usize,
    pub next_meeting_text: Option<String>,
    pub search_active: bool,
    pub search_query: &'a str,
    pub toast: Option<&'a Toast>,
}

/// Output metrics returned by [`render_app`] for scroll clamping and cursor positioning.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOutput {
    pub grid_body_height: u16,
    pub cursor_pos: Option<(u16, u16)>,
}

/// Render the full 6-slice `cal-dash` layout plus any open floating modal.
#[allow(clippy::too_many_arguments)]
pub fn render_app(
    area: Rect,
    buf: &mut Buffer,
    ctx: &RenderContext<'_>,
    details_popup: &mut EventDetailsPopup,
    view_picker: &ViewPickerModal,
    api_error_modal: &ApiErrorModal,
    login_modal: &LoginModal,
    help_modal: &mut HelpModal,
    exit_modal: &ExitModal,
    hyperlinks: &mut HyperlinkRegistry,
) -> RenderOutput {
    let mut output = RenderOutput::default();
    if area.width < 20 || area.height < 14 {
        return output;
    }

    let alert_h = if ctx.alert_banner.is_some() { 1 } else { 0 };
    let inspector_h = if area.height >= 26 { 9 } else { 7 };

    // 6 vertical slices matching spec:
    // 1. Top Header Bar (1)
    // 2. Meeting Alert Banner (0 or 1)
    // 3. Active View (Min(10))
    // 4. Bottom Inspector Strip (9 if h>=26 else 7)
    // 5. Status / Search Bar (1)
    // 6. Context-sensitive Keybinding Bar (1)
    let slices = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(alert_h),
            Constraint::Min(10),
            Constraint::Length(inspector_h),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    // 1. Top Header Bar
    render_top_header(
        slices[0],
        buf,
        ctx.view,
        ctx.selected_date,
        ctx.seven_day_mode,
        ctx.today_work_location,
        ctx.syncing,
        ctx.spinner_tick,
        ctx.last_synced_label,
        ctx.offline,
    );

    // 2. Optional Meeting Alert Banner
    if let Some(alert_text) = ctx.alert_banner {
        render_alert_banner(slices[1], buf, alert_text);
    }

    // 3. Active View
    let selected_id = ctx.selected_event.map(|e| e.id.as_str());
    let is_selected_conflict = ctx.selected_event.is_some_and(|ev| {
        ctx.conflicting_by_date
            .get(&ctx.selected_date)
            .is_some_and(|set| set.contains(&ev.id))
    });

    if ctx.view.is_time_grid() {
        let grid_props = WeekGridProps {
            view: ctx.view,
            selected_date: ctx.selected_date,
            seven_day_mode: ctx.seven_day_mode,
            rows_per_hour: ctx.rows_per_hour,
            scroll_row: ctx.scroll_row,
            events: ctx.visible_events,
            selected_event_id: selected_id,
            working_hours: ctx.working_hours,
            conflicting_by_date: ctx.conflicting_by_date,
        };
        output.grid_body_height = render_week_grid(slices[2], buf, &grid_props);
    } else {
        render_wave2_view_placeholder(slices[2], buf, ctx.view, ctx.selected_date, ctx.day_events);
    }

    // 4. Bottom Inspector Strip
    render_bottom_inspector(
        slices[3],
        buf,
        ctx.view,
        ctx.selected_date,
        ctx.seven_day_mode,
        ctx.day_events,
        ctx.selected_event,
        is_selected_conflict,
        ctx.all_events,
        hyperlinks,
    );

    // 5. Status / Search Bar
    let status = StatusSummary {
        today_count: ctx.today_count,
        week_count: ctx.week_count,
        needs_rsvp_count: ctx.needs_rsvp_count,
        conflicts_today: ctx.conflicts_today,
        next_meeting_text: ctx.next_meeting_text.clone(),
        search_active: ctx.search_active,
        search_query: ctx.search_query,
        search_match_count: ctx.visible_events.len(),
        syncing: ctx.syncing,
        spinner_tick: ctx.spinner_tick,
        toast: ctx.toast,
        show_declined: ctx.show_declined,
    };
    render_status_bar(slices[4], buf, &status);

    // 6. Bottom Keybinding Bar
    let has_meet = ctx
        .selected_event
        .is_some_and(|ev| ev.hangout_link.is_some());
    let has_map = ctx
        .selected_event
        .is_some_and(|ev| ev.primary_location_maps_link().is_some());
    render_keybinding_bar(
        slices[5],
        buf,
        ctx.view,
        ctx.selected_event.is_some(),
        has_meet,
        has_map,
        ctx.search_active,
        !ctx.search_query.is_empty(),
    );

    // Floating Modals (painted in priority order)
    if let Some(ev) = ctx.selected_event {
        details_popup.render(area, buf, ev, is_selected_conflict, hyperlinks);
    }
    view_picker.render(area, buf, ctx.view);
    api_error_modal.render(area, buf, hyperlinks);
    if login_modal.open {
        output.cursor_pos = login_modal.render(area, buf, hyperlinks);
    }
    help_modal.render(area, buf);
    exit_modal.render(area, buf);

    output
}

fn render_wave2_view_placeholder(
    area: Rect,
    buf: &mut Buffer,
    view: CalendarView,
    selected_date: NaiveDate,
    day_events: &[&CalendarEvent],
) {
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }
    let lines = vec![
        Line::default(),
        Line::from(Span::styled(
            format!(
                "{} View — {}",
                view.label(),
                selected_date.format("%B %-d, %Y")
            ),
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!(
                "{} event(s) on selected day (browse in the bottom strip or press v → d / w / f).",
                day_events.len()
            ),
            theme::subtext_style(),
        )),
        Line::from(Span::styled(
            "Full Month / Year / Schedule grids are scheduled for Wave 2.",
            theme::dim_style(),
        )),
    ];
    Paragraph::new(lines)
        .alignment(Alignment::Center)
        .style(theme::base_style())
        .render(area, buf);
}
