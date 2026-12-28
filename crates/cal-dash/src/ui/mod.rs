//! Top-level 6-slice UI layout and module exports for `cal-dash`.

pub mod forms;
pub mod login;
pub mod modals;
pub mod month_grid;
pub mod quick_command;
pub mod schedule_view;
pub mod sidebar;
pub mod status_bar;
pub mod week_grid;
pub mod year_grid;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use chrono_tz::Tz;
use dash_ui::footer::Toast;
use dash_ui::modals::{ExitModal, HelpModal, LinkPickerModal};
use dash_ui::terminal::HyperlinkRegistry;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::models::{
    CalendarEvent, CalendarView, WorkLocationType, WorkingHoursSchedule, YearDaySummary,
};
use crate::ui::forms::{
    DeleteConfirmModal, EventFormModal, MoveConfirmModal, RecurringRsvpModal, RecurringScopeModal,
    WorkLocationModal,
};
use crate::ui::login::LoginModal;
use crate::ui::modals::{
    ApiErrorModal, EventDetailsPopup, MeetingStartAlertModal, TimezoneModalState, TimezoneTarget,
    ViewPickerModal,
};
use crate::ui::month_grid::{render_month_grid, MonthGridProps};
use crate::ui::quick_command::{QuickCommandModal, QuickCommandPhase};
use crate::ui::schedule_view::{render_schedule_view, ScheduleDayGroup, ScheduleViewProps};
use crate::ui::sidebar::render_bottom_inspector;
use crate::ui::status_bar::{
    render_alert_banner, render_keybinding_bar, render_status_bar, render_top_header,
    ActiveModalBarHint, StatusSummary,
};
use crate::ui::week_grid::{render_week_grid, MoveOverlayProps, WeekGridProps};
use crate::ui::year_grid::render_year_grid;

/// Snapshot of state required to render one frame of `cal-dash`.
pub struct RenderContext<'a> {
    pub view: CalendarView,
    pub selected_date: NaiveDate,
    pub seven_day_mode: bool,
    pub show_declined: bool,
    pub schedule_cozy: bool,
    pub rows_per_hour: u16,
    pub scroll_row: u16,
    pub schedule_scroll: &'a Cell<usize>,
    pub visible_events: &'a [&'a CalendarEvent],
    pub all_events: &'a [CalendarEvent],
    pub day_events: &'a [&'a CalendarEvent],
    pub schedule_days: &'a [ScheduleDayGroup<'a>],
    pub selected_event: Option<&'a CalendarEvent>,
    pub moving_event: Option<&'a CalendarEvent>,
    pub alert_modal_event: Option<&'a CalendarEvent>,
    pub working_hours: &'a WorkingHoursSchedule,
    pub conflicting_by_date: &'a HashMap<NaiveDate, HashSet<String>>,
    pub today_work_location: Option<&'a WorkLocationType>,
    pub alert_banner: Option<&'a str>,
    pub move_overlay: Option<MoveOverlayProps<'a>>,
    pub move_status: Option<String>,
    pub syncing: bool,
    pub loading_year_summary: bool,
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
    pub calendar_api_tz: Option<Tz>,
    pub cursor_visible: bool,
}

/// Output metrics returned by [`render_app`] for scroll clamping and cursor positioning.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOutput {
    pub grid_body_height: u16,
    pub cursor_pos: Option<(u16, u16)>,
}

/// Collection of mutable modal states rendered on top of the active calendar view.
pub struct ModalBundle<'a> {
    pub details_popup: &'a mut EventDetailsPopup,
    pub view_picker: &'a ViewPickerModal,
    pub tz_modal: &'a TimezoneModalState,
    pub alert_modal: &'a mut MeetingStartAlertModal,
    pub rsvp_modal: &'a mut RecurringRsvpModal,
    pub event_form: &'a mut EventFormModal,
    pub recurring_scope: &'a RecurringScopeModal,
    pub delete_confirm: &'a DeleteConfirmModal,
    pub move_confirm: &'a MoveConfirmModal,
    pub work_loc_modal: &'a mut WorkLocationModal,
    pub quick_command: &'a mut QuickCommandModal,
    pub link_picker: &'a mut LinkPickerModal,
    pub api_error_modal: &'a ApiErrorModal,
    pub login_modal: &'a LoginModal,
    pub help_modal: &'a mut HelpModal,
    pub exit_modal: &'a ExitModal,
}

/// Render the full 6-slice `cal-dash` layout plus any open floating modal.
pub fn render_app<F>(
    area: Rect,
    buf: &mut Buffer,
    ctx: &RenderContext<'_>,
    year_summary_fn: F,
    modals: &mut ModalBundle<'_>,
    hyperlinks: &mut HyperlinkRegistry,
) -> RenderOutput
where
    F: Fn(NaiveDate) -> YearDaySummary,
{
    let mut output = RenderOutput::default();
    if area.width < 20 || area.height < 14 {
        return output;
    }

    let alert_h = if ctx.alert_banner.is_some() { 1 } else { 0 };
    let inspector_h = if area.height >= 26 { 9 } else { 7 };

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
        ctx.rows_per_hour,
        ctx.schedule_cozy,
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

    match ctx.view {
        CalendarView::Day | CalendarView::Week | CalendarView::FourDay => {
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
                move_overlay: ctx.move_overlay.as_ref(),
                cursor_visible: ctx.cursor_visible,
            };
            output.grid_body_height = render_week_grid(slices[2], buf, &grid_props);
        }
        CalendarView::Month => {
            render_month_grid(
                slices[2],
                buf,
                &MonthGridProps {
                    selected_date: ctx.selected_date,
                    seven_day_mode: ctx.seven_day_mode,
                    visible_events: ctx.visible_events,
                    selected_event_id: selected_id,
                    cursor_visible: ctx.cursor_visible,
                },
            );
        }
        CalendarView::Year => {
            render_year_grid(
                slices[2],
                buf,
                ctx.selected_date,
                ctx.loading_year_summary,
                ctx.spinner_tick,
                year_summary_fn,
            );
        }
        CalendarView::Schedule => {
            render_schedule_view(
                slices[2],
                buf,
                &ScheduleViewProps {
                    days: ctx.schedule_days,
                    selected_date: ctx.selected_date,
                    selected_event_id: selected_id,
                    schedule_cozy: ctx.schedule_cozy,
                    conflicting_by_date: ctx.conflicting_by_date,
                    syncing: ctx.syncing,
                    spinner_tick: ctx.spinner_tick,
                    search_query: ctx.search_query,
                    scroll: ctx.schedule_scroll,
                    cursor_visible: ctx.cursor_visible,
                },
            );
        }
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
        ctx.moving_event,
        is_selected_conflict,
        ctx.all_events,
        ctx.cursor_visible,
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
        move_status: ctx.move_status.clone(),
        syncing: ctx.syncing,
        spinner_tick: ctx.spinner_tick,
        toast: ctx.toast,
        show_declined: ctx.show_declined,
    };
    render_status_bar(slices[4], buf, &status);

    // 6. Bottom Keybinding Bar (context-sensitive for active modal, Move Mode, search, or view)
    let active_modal_hint = if modals.move_confirm.open {
        Some(ActiveModalBarHint::MoveConfirm)
    } else if modals.event_form.open {
        Some(ActiveModalBarHint::EventForm)
    } else if modals.rsvp_modal.open {
        Some(ActiveModalBarHint::RecurringRsvp)
    } else if modals.work_loc_modal.open {
        Some(ActiveModalBarHint::WorkLocation)
    } else if modals.quick_command.open {
        if modals.quick_command.phase == QuickCommandPhase::Preview {
            Some(ActiveModalBarHint::QuickCommandPreview)
        } else {
            Some(ActiveModalBarHint::QuickCommandInput)
        }
    } else if modals.tz_modal.open {
        Some(ActiveModalBarHint::Timezone {
            is_secondary: modals.tz_modal.target == TimezoneTarget::Secondary,
        })
    } else if modals.view_picker.open {
        Some(ActiveModalBarHint::ViewPicker)
    } else if modals.alert_modal.open && ctx.alert_modal_event.is_some() {
        Some(ActiveModalBarHint::MeetingStartAlert)
    } else if modals.details_popup.open && ctx.selected_event.is_some() {
        Some(ActiveModalBarHint::EventDetailsPopup)
    } else if modals.delete_confirm.open {
        Some(ActiveModalBarHint::DeleteConfirm)
    } else if modals.recurring_scope.open {
        Some(ActiveModalBarHint::RecurringScope)
    } else if modals.link_picker.open {
        Some(ActiveModalBarHint::LinkPicker)
    } else {
        None
    };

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
        ctx.move_overlay.is_some(),
        active_modal_hint,
    );

    // Floating Modals
    if let Some(ev) = ctx.selected_event {
        modals
            .details_popup
            .render(area, buf, ev, is_selected_conflict, hyperlinks);
    }
    if let Some(alert_ev) = ctx.alert_modal_event {
        let alert_conflict = alert_ev
            .start_local()
            .map(|dt| dt.date_naive())
            .and_then(|d| ctx.conflicting_by_date.get(&d))
            .is_some_and(|set| set.contains(&alert_ev.id));
        modals
            .alert_modal
            .render(area, buf, alert_ev, alert_conflict, hyperlinks);
    }
    if let Some(c) = modals.rsvp_modal.render(area, buf) {
        output.cursor_pos = Some(c);
    }
    if let Some(c) = modals.event_form.render(area, buf) {
        output.cursor_pos = Some(c);
    }
    modals.recurring_scope.render(area, buf);
    modals.delete_confirm.render(area, buf);
    modals.move_confirm.render(area, buf);
    if let Some(c) = modals.work_loc_modal.render(area, buf) {
        output.cursor_pos = Some(c);
    }
    if let Some(c) = modals.quick_command.render(
        area,
        buf,
        ctx.selected_date,
        ctx.selected_event,
        ctx.spinner_tick,
    ) {
        output.cursor_pos = Some(c);
    }
    modals.link_picker.render(area, buf);
    modals.view_picker.render(area, buf, ctx.view);
    modals.tz_modal.render(area, buf, ctx.calendar_api_tz);
    modals.api_error_modal.render(area, buf, hyperlinks);
    if modals.login_modal.open {
        output.cursor_pos = modals.login_modal.render(area, buf, hyperlinks);
    }
    modals.help_modal.render(area, buf);
    modals.exit_modal.render(area, buf);

    output
}
