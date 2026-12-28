//! Main async application controller, event loop, background calendar sync,
//! multi-view navigation, dual timezone management, 3-tier meeting notifications,
//! optimistic mutations (RSVP, EventForm/$EDITOR, Delete, WorkLocation), and Move Mode.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, NaiveDate, Timelike, Utc, Weekday};
use chrono_tz::Tz;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dash_auth::{
    expand_tilde, save_client_credentials_from_json, save_client_credentials_from_pair,
    start_login_session, ClientCredentials, TokenManager, SCOPE_CALENDAR,
};
use dash_ui::footer::Toast;
use dash_ui::modals::{
    open_url, ExitAction, ExitModal, HelpModal, LinkPickerAction, LinkPickerModal, OpenUrlStatus,
    EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, copy_to_clipboard,
    emit_osc8_overlay_with_cursor, enter_terminal, is_kmux_managed, restore_terminal,
    run_external_editor, set_pin_icon, set_window_title, HyperlinkRegistry,
};
use dash_ui::theme::{self, ThemeMode, ThemeWatcher};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};

use crate::client::{classify_api_error, CalendarClient, FetchedEventsWindow, PrimaryCalendarMeta};
use crate::config::{icons, AppPaths, Config};
use crate::contacts::{Contact, ContactDirectory, PeopleClient};
use crate::models::{
    active_tz, clamp_weekday_for_5day, compute_conflicting_ids, first_day_of_month,
    last_day_of_month, now_local, parse_tz, resolve_and_apply_startup_timezones, same_timezone,
    secondary_tz, set_active_tz, set_secondary_tz, shift_month, start_of_week,
    upcoming_meeting_countdown_minutes, CalendarCacheFile, CalendarEvent, CalendarStateFile,
    CalendarView, EventFormDraft, RsvpScope, RsvpStatus, WorkLocationType, YearDaySummary,
};
use crate::move_slots::{
    can_move_event, compute_candidate_slots, local_busy_intervals, other_human_attendee_count,
    required_other_attendee_emails, CandidateSlot, FreeBusyWeekData, SlotSearchParams,
};
use crate::nl_command::{
    build_nl_prompt, invoke_agy_nl_planner, resolve_nl_plan, ResolvedNlAction, ResolvedNlPlan,
};
use crate::notifications::{NotificationState, TerminalBadgeController};
use crate::routing::{
    classify_cross_dash_url, collect_event_links, parse_event_cli_arg, resolve_sibling_binary,
    CrossDashTarget,
};
use crate::ui::forms::{
    DeleteConfirmAction, DeleteConfirmModal, EventFormAction, EventFormModal, MoveConfirmAction,
    MoveConfirmModal, RecurringOpKind, RecurringRsvpAction, RecurringRsvpModal,
    RecurringScopeAction, RecurringScopeModal, WorkLocationAction, WorkLocationModal,
};
use crate::ui::login::{LoginModal, LoginModalAction};
use crate::ui::modals::{
    build_help_modal, ApiErrorAction, ApiErrorModal, EventDetailsAction, EventDetailsPopup,
    MeetingStartAlertAction, MeetingStartAlertModal, TimezoneModalAction, TimezoneModalState,
    TimezoneTarget, ViewPickerAction, ViewPickerModal,
};
use crate::ui::quick_command::{QuickCommandAction, QuickCommandModal};
use crate::ui::schedule_view::ScheduleDayGroup;
use crate::ui::week_grid::{visible_dates_for_grid, MoveOverlayProps};
use crate::ui::{render_app, ModalBundle, RenderContext};

const IDLE_PIN_TODAY_SECS: u64 = 300;
const FOCUS_SYNC_MIN_GAP_SECS: u64 = 300;
const IDLE_SYNC_INTERVAL_SECS: u64 = 7200;
const ACTIVE_INTERACTION_WINDOW_SECS: u64 = 300;
const CURSOR_BLINK_MS: u64 = 500;
const PENDING_RSVP_HOLD_SECS: u64 = 12;

/// Compute the effective periodic sync interval based on focus and recent interaction.
///
/// - When `poll_interval_secs == 0`, returns `0` (disabled).
/// - When focused AND interacted within the last 5 minutes, returns `poll_interval_secs`.
/// - Otherwise backs off to `7200s` (2 hours, or `poll_interval_secs` if larger).
pub fn effective_periodic_sync_interval_secs(
    poll_interval_secs: u64,
    focused: bool,
    idle_secs: u64,
) -> u64 {
    if poll_interval_secs == 0 {
        return 0;
    }
    if focused && idle_secs < ACTIVE_INTERACTION_WINDOW_SECS {
        poll_interval_secs
    } else {
        IDLE_SYNC_INTERVAL_SECS.max(poll_interval_secs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppExit {
    Quit,
    Restart,
}

pub fn exit_code_for(exit: AppExit) -> i32 {
    match exit {
        AppExit::Quit => 0,
        AppExit::Restart => EXIT_CODE_RESTART,
    }
}

pub fn cleanup_terminal_on_exit(exit: AppExit) {
    let mut stdout = io::stdout();
    match exit {
        AppExit::Quit => {
            let _ = clear_terminal_badges_on_quit(&mut stdout);
        }
        AppExit::Restart => {
            let _ = clear_terminal_badges_on_restart(&mut stdout);
        }
    }
    let _ = restore_terminal();
}

#[derive(Debug, Clone)]
struct PendingRsvp {
    event_id: String,
    series_base_id: String,
    scope: RsvpScope,
    min_start_ts: Option<i64>,
    status: RsvpStatus,
    in_flight: bool,
    resync_queued: bool,
    completed_at: Option<Instant>,
}

impl PendingRsvp {
    fn should_retain(&self, now: Instant) -> bool {
        if self.in_flight || self.resync_queued {
            return true;
        }
        self.completed_at.is_some_and(|t| {
            now.saturating_duration_since(t) < StdDuration::from_secs(PENDING_RSVP_HOLD_SECS)
        })
    }

    fn applies_to(&self, ev: &CalendarEvent) -> bool {
        match self.scope {
            RsvpScope::ThisInstance => ev.id == self.event_id,
            RsvpScope::AllEvents => {
                ev.id == self.event_id || ev.recurring_series_base_id() == self.series_base_id
            }
            RsvpScope::ThisAndFollowing => {
                if ev.id == self.event_id {
                    return true;
                }
                if ev.recurring_series_base_id() != self.series_base_id {
                    return false;
                }
                let Some(min_ts) = self.min_start_ts else {
                    return true;
                };
                ev.start_local()
                    .map(|dt| dt.timestamp() >= min_ts)
                    .unwrap_or(false)
            }
        }
    }
}

#[derive(Debug, Clone)]
struct MoveModeState {
    moving_event: CalendarEvent,
    return_view: Option<CalendarView>,
    ignore_guests: bool,
    all_grid_hours: bool,
    freebusy_by_week: HashMap<NaiveDate, FreeBusyWeekData>,
    freebusy_loading_weeks: HashSet<NaiveDate>,
    slots: Vec<CandidateSlot>,
    cursor_slot_idx: Option<usize>,
}

#[derive(Debug)]
enum BgEvent {
    EventsLoaded {
        window_start: NaiveDate,
        window_end: NaiveDate,
        data: FetchedEventsWindow,
    },
    EventsFailed(String),
    YearSummaryLoaded {
        year: i32,
        summary: HashMap<String, YearDaySummary>,
    },
    YearSummaryFailed {
        year: i32,
        error: String,
    },
    PrimaryMetaLoaded(PrimaryCalendarMeta),
    StartupEventResolved(Option<Box<CalendarEvent>>),
    ContactsLoaded(Vec<Contact>),
    RsvpCompleted {
        event_id: String,
        status: RsvpStatus,
        result: Result<(), String>,
    },
    EventSaved {
        result: Result<Box<CalendarEvent>, String>,
    },
    EventDeleted {
        result: Result<(), String>,
    },
    EventMoved {
        result: Result<Box<CalendarEvent>, String>,
    },
    WorkLocationSaved {
        date: NaiveDate,
        result: Result<Box<CalendarEvent>, String>,
    },
    FreeBusyLoaded {
        week_key: NaiveDate,
        result: Result<FreeBusyWeekData, String>,
    },
    NlPlanReady {
        request_id: u64,
        result: Result<ResolvedNlPlan, String>,
    },
    NlExecutionDone {
        applied: usize,
        errors: Vec<String>,
    },
    LoginSessionStarted {
        auth_url: String,
        ssh_tunnel_cmd: String,
        port: u16,
    },
    LoginSessionFailed(String),
    LoginCompleted,
}

pub struct App {
    pub config: Config,
    pub config_path: PathBuf,
    pub paths: AppPaths,
    pub offline: bool,
    pub poll_interval_secs: u64,

    // Domain & cache
    pub state: CalendarStateFile,
    pub cache: CalendarCacheFile,
    pub selected_date: NaiveDate,
    pub selected_event_id: Option<String>,
    pub scroll_row: u16,
    pub grid_body_height: u16,
    pub schedule_scroll: Cell<usize>,
    pub loaded_window: Option<(NaiveDate, NaiveDate)>,
    pub synced_window: Option<(NaiveDate, NaiveDate)>,
    pub year_summary_loading: HashSet<i32>,
    pub pending_startup_event: Option<String>,
    pub contacts: ContactDirectory,

    // Search, notifications, mutations & Move Mode
    pub search_active: bool,
    pub search_query: String,
    pub notifications: NotificationState,
    pub badges: TerminalBadgeController,
    pending_rsvps: Vec<PendingRsvp>,
    move_mode: Option<MoveModeState>,
    needs_terminal_clear: bool,
    pending_scroll_to_now: bool,

    // Sync & runtime
    client: Option<CalendarClient>,
    people_client: Option<PeopleClient>,
    bg_tx: mpsc::UnboundedSender<BgEvent>,
    bg_rx: mpsc::UnboundedReceiver<BgEvent>,
    syncing: bool,
    spinner_tick: usize,
    last_synced_at: Option<DateTime<Utc>>,
    last_sync_started: Option<Instant>,
    last_interaction: Instant,
    focused: bool,
    cursor_visible: bool,
    last_cursor_toggle: Instant,
    toast: Option<Toast>,

    // Modals & UI helpers
    details_popup: EventDetailsPopup,
    view_picker: ViewPickerModal,
    tz_modal: TimezoneModalState,
    alert_modal: MeetingStartAlertModal,
    rsvp_modal: RecurringRsvpModal,
    event_form: EventFormModal,
    recurring_scope: RecurringScopeModal,
    delete_confirm: DeleteConfirmModal,
    move_confirm: MoveConfirmModal,
    work_loc_modal: WorkLocationModal,
    quick_command: QuickCommandModal,
    link_picker: LinkPickerModal,
    api_error_modal: ApiErrorModal,
    login_modal: LoginModal,
    login_manual_tx: Option<oneshot::Sender<String>>,
    login_task: Option<tokio::task::JoinHandle<()>>,
    help_modal: HelpModal,
    exit_modal: ExitModal,
    hyperlinks: HyperlinkRegistry,
    theme_watcher: ThemeWatcher,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        config_path: PathBuf,
        paths: AppPaths,
        startup_event: Option<String>,
        startup_date: Option<NaiveDate>,
        offline: bool,
        poll_interval_secs: u64,
    ) -> Result<Self> {
        let mut state = CalendarStateFile::load(&paths.state_file);
        let cache = CalendarCacheFile::load(&paths.cache_file);

        resolve_and_apply_startup_timezones(&state, &cache);

        if !paths.state_file.exists() {
            if let Some(v) = config.parsed_default_view() {
                state.view = v;
            }
            if let Some(seven) = config.seven_day_mode {
                state.seven_day_mode = seven;
            }
            state.show_declined = config.effective_show_declined();
        }
        if !matches!(state.rows_per_hour, 2 | 4 | 6) {
            state.rows_per_hour = 4;
        }

        let today = now_local().date_naive();
        let selected_date = startup_date.unwrap_or_else(|| {
            if matches!(state.view, CalendarView::Week | CalendarView::Month)
                && !state.seven_day_mode
            {
                clamp_weekday_for_5day(today)
            } else {
                today
            }
        });

        if let Some(sd) = startup_date {
            if matches!(state.view, CalendarView::Week | CalendarView::Month)
                && !state.seven_day_mode
                && matches!(sd.weekday(), Weekday::Sat | Weekday::Sun)
            {
                state.seven_day_mode = true;
            }
        }

        let last_synced_at = cache
            .last_synced_rfc3339
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        let (bg_tx, bg_rx) = mpsc::unbounded_channel();

        let mut app = Self {
            config,
            config_path,
            paths,
            offline,
            poll_interval_secs,
            state,
            cache,
            selected_date,
            selected_event_id: None,
            scroll_row: 0,
            grid_body_height: 24,
            schedule_scroll: Cell::new(0),
            loaded_window: None,
            synced_window: None,
            year_summary_loading: HashSet::new(),
            pending_startup_event: startup_event.as_deref().map(parse_event_cli_arg),
            contacts: ContactDirectory::default(),
            search_active: false,
            search_query: String::new(),
            notifications: NotificationState::default(),
            badges: TerminalBadgeController::default(),
            pending_rsvps: Vec::new(),
            move_mode: None,
            needs_terminal_clear: false,
            pending_scroll_to_now: startup_event.is_none(),
            client: None,
            people_client: None,
            bg_tx,
            bg_rx,
            syncing: false,
            spinner_tick: 0,
            last_synced_at,
            last_sync_started: None,
            last_interaction: Instant::now(),
            focused: true,
            cursor_visible: true,
            last_cursor_toggle: Instant::now(),
            toast: None,
            details_popup: EventDetailsPopup::default(),
            view_picker: ViewPickerModal::default(),
            tz_modal: TimezoneModalState::default(),
            alert_modal: MeetingStartAlertModal::default(),
            rsvp_modal: RecurringRsvpModal::default(),
            event_form: EventFormModal::default(),
            recurring_scope: RecurringScopeModal::default(),
            delete_confirm: DeleteConfirmModal::default(),
            move_confirm: MoveConfirmModal::default(),
            work_loc_modal: WorkLocationModal::default(),
            quick_command: QuickCommandModal::default(),
            link_picker: LinkPickerModal::default(),
            api_error_modal: ApiErrorModal::default(),
            login_modal: LoginModal::default(),
            login_manual_tx: None,
            login_task: None,
            help_modal: build_help_modal(),
            exit_modal: ExitModal::with_title(" Exit cal-dash "),
            hyperlinks: HyperlinkRegistry::new(),
            theme_watcher: ThemeWatcher::new(),
        };

        app.scroll_to_now();

        if let Some(target) = app.pending_startup_event.clone() {
            if app.focus_cached_event(&target) {
                app.pending_startup_event = None;
            }
        }
        if app.selected_event_id.is_none() {
            if app.state.view == CalendarView::Schedule {
                app.snap_schedule_selection_near(app.selected_date);
            } else {
                app.select_default_event_for_day();
            }
        }

        Ok(app)
    }

    pub async fn run(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        should_exit: Arc<AtomicBool>,
        should_restart: Arc<AtomicBool>,
    ) -> Result<AppExit> {
        {
            let mut stdout = io::stdout();
            let _ = set_window_title(&mut stdout, "cal-dash");
            if is_kmux_managed() {
                let _ = set_pin_icon(&mut stdout, icons::CALENDAR);
            }
        }

        if !self.offline {
            self.init_auth_and_sync().await;
        } else {
            self.toast = Some(Toast::info("Offline mode — browsing cached calendar"));
        }

        self.check_meeting_notifications();

        let mut last_tick = Instant::now();

        loop {
            if should_exit.load(AtomicOrdering::Relaxed) {
                self.save_state();
                return Ok(AppExit::Quit);
            }
            if should_restart.load(AtomicOrdering::Relaxed) {
                self.save_state();
                return Ok(AppExit::Restart);
            }

            while let Ok(ev) = self.bg_rx.try_recv() {
                self.handle_bg_event(ev).await;
            }

            if last_tick.elapsed() >= StdDuration::from_millis(120) {
                last_tick = Instant::now();
                self.spinner_tick = self.spinner_tick.wrapping_add(1);
                if self.login_modal.open {
                    self.login_modal.tick();
                }
                if self.toast.as_ref().is_some_and(Toast::is_expired_now) {
                    self.toast = None;
                }
                let now_inst = Instant::now();
                self.pending_rsvps.retain(|p| p.should_retain(now_inst));
                if !self.focused {
                    self.cursor_visible = true;
                } else if self.last_cursor_toggle.elapsed()
                    >= StdDuration::from_millis(CURSOR_BLINK_MS)
                {
                    self.cursor_visible = !self.cursor_visible;
                    self.last_cursor_toggle = now_inst;
                }
                self.maybe_idle_pin_to_today();
                self.maybe_periodic_sync();
                self.check_meeting_notifications();
            }

            if self.needs_terminal_clear {
                self.needs_terminal_clear = false;
                let _ = terminal.clear();
            }

            self.draw_frame(terminal)?;

            if event::poll(StdDuration::from_millis(80))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        self.last_interaction = Instant::now();
                        self.cursor_visible = true;
                        self.last_cursor_toggle = Instant::now();
                        self.notifications.clear_active_alert();
                        if let Some(exit) = self.handle_key(key).await {
                            self.save_state();
                            return Ok(exit);
                        }
                        self.check_meeting_notifications();
                    }
                    Event::Paste(text) => {
                        self.last_interaction = Instant::now();
                        self.cursor_visible = true;
                        self.last_cursor_toggle = Instant::now();
                        self.notifications.clear_active_alert();
                        if self.login_modal.open {
                            let action = self.login_modal.handle_paste(&text);
                            self.handle_login_action(action).await;
                        } else if self.quick_command.open {
                            self.quick_command.handle_paste(&text);
                        } else if self.event_form.open {
                            self.event_form.handle_paste(&text);
                        } else if self.rsvp_modal.open && self.rsvp_modal.note_focused {
                            self.rsvp_modal.note_input.insert_str(text.trim());
                        } else if self.work_loc_modal.open && self.work_loc_modal.editing_label {
                            self.work_loc_modal.label_input.insert_str(text.trim());
                        } else if self.tz_modal.open && self.tz_modal.editing_filter {
                            self.tz_modal.filter.push_str(text.trim());
                            self.tz_modal.selected_idx = 0;
                        } else if self.search_active {
                            self.search_query.push_str(text.trim());
                            self.ensure_valid_selection();
                        }
                    }
                    Event::FocusGained => {
                        self.focused = true;
                        self.cursor_visible = true;
                        self.last_cursor_toggle = Instant::now();
                        self.notifications.clear_active_alert();
                        self.check_meeting_notifications();
                        self.maybe_focus_gain_sync();
                    }
                    Event::FocusLost => {
                        self.focused = false;
                        self.cursor_visible = true;
                    }
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }
        }
    }

    async fn init_auth_and_sync(&mut self) {
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        match TokenManager::load(&secret_path, &self.paths.token_file) {
            Ok(tm) => {
                if !tm.has_scope(SCOPE_CALENDAR).await {
                    self.open_login_wizard();
                    self.login_modal.error = Some(
                        "Existing OAuth token is missing Google Calendar scope — please authorize."
                            .to_string(),
                    );
                    self.start_login_task();
                    return;
                }
                let tm_arc = Arc::new(tm);
                self.client = Some(CalendarClient::new(Arc::clone(&tm_arc)));
                self.people_client = Some(PeopleClient::new(tm_arc, self.config.enable_contacts));
                self.trigger_sync(true);
                self.trigger_primary_meta();
                self.trigger_contacts_fetch();
                if self.state.view == CalendarView::Year {
                    self.ensure_year_summary_loaded(self.selected_date.year());
                }
                if let Some(target) = self.pending_startup_event.clone() {
                    self.trigger_startup_event_lookup(target);
                }
            }
            Err(_) => {
                self.open_login_wizard();
                if self.login_modal.step == crate::ui::login::LoginStep::Authorize {
                    self.start_login_task();
                }
            }
        }
    }

    fn trigger_contacts_fetch(&self) {
        if self.offline || !self.config.enable_contacts {
            return;
        }
        let Some(people) = self.people_client.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            if let Ok(list) = people.fetch_contacts().await {
                if !list.is_empty() {
                    let _ = tx.send(BgEvent::ContactsLoaded(list));
                }
            }
        });
    }

    fn open_login_wizard(&mut self) {
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let has_secret = ClientCredentials::load(&secret_path).is_ok();
        let existing_str = secret_path.to_string_lossy().to_string();
        self.login_modal
            .open_for_state(has_secret, Some(&existing_str));
    }

    fn cancel_login_task(&mut self) {
        self.login_manual_tx = None;
        if let Some(handle) = self.login_task.take() {
            handle.abort();
        }
    }

    fn start_login_task(&mut self) {
        self.cancel_login_task();
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let token_file = self.paths.token_file.clone();
        let port = self.config.oauth_port;
        let scopes = self.config.required_scopes();
        let tx = self.bg_tx.clone();
        let (manual_tx, manual_rx) = oneshot::channel::<String>();
        self.login_manual_tx = Some(manual_tx);

        let handle = tokio::spawn(async move {
            match start_login_session("cal-dash", &secret_path, &token_file, port, &scopes).await {
                Ok(session) => {
                    let _ = tx.send(BgEvent::LoginSessionStarted {
                        auth_url: session.auth_url().to_string(),
                        ssh_tunnel_cmd: session.ssh_tunnel_cmd().to_string(),
                        port: session.port(),
                    });
                    match session.wait_and_complete_with_manual(manual_rx).await {
                        Ok(_) => {
                            let _ = tx.send(BgEvent::LoginCompleted);
                        }
                        Err(err) => {
                            let _ = tx.send(BgEvent::LoginSessionFailed(format!("{err:#}")));
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::LoginSessionFailed(format!("{err:#}")));
                }
            }
        });
        self.login_task = Some(handle);
    }

    async fn handle_login_action(&mut self, action: LoginModalAction) {
        match action {
            LoginModalAction::None => {}
            LoginModalAction::Close => self.cancel_login_task(),
            LoginModalAction::SavePairAndStart {
                client_id,
                client_secret,
            } => {
                match save_client_credentials_from_pair(
                    &self.paths.auth,
                    &client_id,
                    &client_secret,
                ) {
                    Ok(_) => {
                        self.config.client_secret_path = None;
                        self.login_modal.enter_step_authorize();
                        self.start_login_task();
                    }
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
                }
            }
            LoginModalAction::SaveJsonAndStart(raw_json) => {
                match save_client_credentials_from_json(&self.paths.auth, &raw_json) {
                    Ok(_) => {
                        self.config.client_secret_path = None;
                        self.login_modal.enter_step_authorize();
                        self.start_login_task();
                    }
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
                }
            }
            LoginModalAction::SavePathAndStart(path) => {
                let expanded = expand_tilde(&path);
                match ClientCredentials::load(&expanded) {
                    Ok(_) => {
                        self.config.client_secret_path = Some(expanded);
                        let _ = self.config.save(&self.config_path);
                        self.login_modal.enter_step_authorize();
                        self.start_login_task();
                    }
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
                }
            }
            LoginModalAction::BackToCredentials => self.cancel_login_task(),
            LoginModalAction::RestartSession => self.start_login_task(),
            LoginModalAction::SubmitRedirect(raw) => {
                if let Some(tx) = self.login_manual_tx.take() {
                    let _ = tx.send(raw);
                } else {
                    self.login_modal.error =
                        Some("OAuth session is not active — press Ctrl-r to restart.".to_string());
                }
            }
            LoginModalAction::CopyAuthUrl(_) => {}
            LoginModalAction::OpenAuthUrl(url) => self.open_external_url(&url),
        }
    }

    async fn handle_bg_event(&mut self, ev: BgEvent) {
        match ev {
            BgEvent::EventsLoaded {
                window_start,
                window_end,
                data,
            } => {
                self.syncing = false;
                self.loaded_window = Some(match self.loaded_window {
                    Some((lo, hi)) => (lo.min(window_start), hi.max(window_end)),
                    None => (window_start, window_end),
                });
                self.synced_window = Some((window_start, window_end));
                self.merge_fetched_events(window_start, window_end, data);
                self.last_synced_at = Some(Utc::now());
                self.cache.last_synced_rfc3339 = self.last_synced_at.map(|t| t.to_rfc3339());
                let _ = self.cache.save(&self.paths.cache_file);

                for p in &mut self.pending_rsvps {
                    p.resync_queued = false;
                }

                if let Some(target) = self.pending_startup_event.clone() {
                    if self.focus_cached_event(&target) {
                        self.pending_startup_event = None;
                    }
                }
                if self.move_mode.is_some() {
                    self.recompute_move_slots();
                } else if self.state.view == CalendarView::Schedule
                    && self.selected_event().is_none()
                {
                    self.snap_schedule_selection_near(self.selected_date);
                } else {
                    self.ensure_valid_selection();
                }
                self.check_meeting_notifications();
            }
            BgEvent::EventsFailed(err) => {
                self.syncing = false;
                if let Some(info) = classify_api_error(&err) {
                    self.api_error_modal.show(info);
                } else {
                    self.toast = Some(Toast::error(err));
                }
            }
            BgEvent::YearSummaryLoaded { year, summary } => {
                self.year_summary_loading.remove(&year);
                self.cache.year_summaries.insert(year, summary);
                let _ = self.cache.save(&self.paths.cache_file);
            }
            BgEvent::YearSummaryFailed { year, error } => {
                self.year_summary_loading.remove(&year);
                self.toast = Some(Toast::warning(format!(
                    "Year {year} overview failed: {error}"
                )));
            }
            BgEvent::PrimaryMetaLoaded(meta) => {
                if meta.email.is_some() {
                    self.cache.user_email = meta.email;
                }
                if meta.timezone.is_some() {
                    self.cache.timezone = meta.timezone;
                }
                if meta.working_hours.enabled {
                    self.cache.working_hours = meta.working_hours;
                }
                let _ = self.cache.save(&self.paths.cache_file);
            }
            BgEvent::StartupEventResolved(Some(ev)) => {
                let ev = *ev;
                let target_id = ev.id.clone();
                self.upsert_cached_event(ev);
                self.focus_cached_event(&target_id);
                self.pending_startup_event = None;
                self.ensure_window_loaded();
            }
            BgEvent::StartupEventResolved(None) => {
                if let Some(target) = self.pending_startup_event.take() {
                    self.toast = Some(Toast::warning(format!("Event not found: {target}")));
                }
            }
            BgEvent::ContactsLoaded(list) => {
                self.contacts.set_remote_contacts(list);
            }
            BgEvent::RsvpCompleted {
                event_id,
                status,
                result,
            } => {
                let now_inst = Instant::now();
                for p in &mut self.pending_rsvps {
                    if p.event_id == event_id && p.in_flight {
                        p.in_flight = false;
                        p.completed_at = Some(now_inst);
                        p.resync_queued = true;
                    }
                }
                match result {
                    Ok(()) => {
                        self.toast =
                            Some(Toast::success(format!("RSVP updated: {}", status.label())));
                        self.trigger_sync(true);
                    }
                    Err(err) => {
                        self.pending_rsvps.retain(|p| p.event_id != event_id);
                        self.toast = Some(Toast::error(format!("RSVP failed: {err}")));
                        self.trigger_sync(true);
                    }
                }
            }
            BgEvent::EventSaved { result } => match result {
                Ok(saved) => {
                    let ev = *saved;
                    let id = ev.id.clone();
                    if let Some(dt) = ev.start_local() {
                        self.selected_date = dt.date_naive();
                    } else if let Some(sd) = ev.start_date {
                        self.selected_date = sd;
                    }
                    self.upsert_cached_event(ev);
                    self.selected_event_id = Some(id);
                    self.cache.year_summaries.clear();
                    let _ = self.cache.save(&self.paths.cache_file);
                    self.toast = Some(Toast::success("Event saved"));
                    self.trigger_sync(true);
                }
                Err(err) => {
                    self.toast = Some(Toast::error(format!("Save failed: {err}")));
                }
            },
            BgEvent::EventDeleted { result } => match result {
                Ok(()) => {
                    self.cache.year_summaries.clear();
                    let _ = self.cache.save(&self.paths.cache_file);
                    self.toast = Some(Toast::success("Event deleted"));
                    self.trigger_sync(true);
                }
                Err(err) => {
                    self.toast = Some(Toast::error(format!("Delete failed: {err}")));
                    self.trigger_sync(true);
                }
            },
            BgEvent::EventMoved { result } => match result {
                Ok(moved) => {
                    let ev = *moved;
                    let id = ev.id.clone();
                    if let Some(dt) = ev.start_local() {
                        self.selected_date = dt.date_naive();
                    }
                    self.upsert_cached_event(ev);
                    self.selected_event_id = Some(id);
                    self.cache.year_summaries.clear();
                    let _ = self.cache.save(&self.paths.cache_file);
                    self.toast = Some(Toast::success("Event moved"));
                    self.trigger_sync(true);
                }
                Err(err) => {
                    self.toast = Some(Toast::error(format!("Move failed: {err}")));
                    self.trigger_sync(true);
                }
            },
            BgEvent::WorkLocationSaved { date, result } => match result {
                Ok(ev) => {
                    let ev = *ev;
                    self.cache
                        .events
                        .retain(|e| !(e.event_type == "workingLocation" && e.occurs_on_date(date)));
                    self.cache.events.push(ev);
                    let _ = self.cache.save(&self.paths.cache_file);
                    self.toast = Some(Toast::success("Working location updated"));
                }
                Err(err) => {
                    self.toast = Some(Toast::error(format!("Working location failed: {err}")));
                    self.trigger_sync(true);
                }
            },
            BgEvent::FreeBusyLoaded { week_key, result } => {
                if let Some(ref mut mm) = self.move_mode {
                    mm.freebusy_loading_weeks.remove(&week_key);
                    match result {
                        Ok(data) => {
                            mm.freebusy_by_week.insert(week_key, data);
                            self.recompute_move_slots();
                        }
                        Err(err) => {
                            self.toast =
                                Some(Toast::warning(format!("FreeBusy lookup failed: {err}")));
                        }
                    }
                }
            }
            BgEvent::NlPlanReady { request_id, result } => {
                self.quick_command.receive_plan(request_id, result);
            }
            BgEvent::NlExecutionDone { applied, errors } => {
                self.cache.year_summaries.clear();
                if errors.is_empty() {
                    let noun = if applied == 1 { "action" } else { "actions" };
                    self.toast = Some(Toast::success(format!("Applied {applied} {noun}")));
                } else {
                    self.toast = Some(Toast::warning(format!(
                        "Applied {applied}, {} failed: {}",
                        errors.len(),
                        errors[0]
                    )));
                }
                self.trigger_sync(true);
            }
            BgEvent::LoginSessionStarted {
                auth_url,
                ssh_tunnel_cmd,
                port,
            } => {
                self.login_modal.set_waiting(auth_url, ssh_tunnel_cmd, port);
            }
            BgEvent::LoginSessionFailed(err) => {
                self.login_modal.error = Some(err);
            }
            BgEvent::LoginCompleted => {
                self.cancel_login_task();
                self.login_modal.close();
                self.toast = Some(Toast::success("Signed in to Google Calendar"));
                self.init_auth_and_sync().await;
            }
        }
    }

    fn upsert_cached_event(&mut self, ev: CalendarEvent) {
        if let Some(existing) = self.cache.events.iter_mut().find(|e| e.id == ev.id) {
            *existing = ev;
        } else {
            self.cache.events.push(ev);
        }
    }

    fn merge_fetched_events(
        &mut self,
        window_start: NaiveDate,
        window_end: NaiveDate,
        mut data: FetchedEventsWindow,
    ) {
        for (mid, rules) in data.master_recurrence_updates {
            self.cache.master_recurrence.insert(mid, rules);
        }
        if let Some(tz_str) = data.calendar_timezone {
            self.cache.timezone = Some(tz_str);
        }

        // Preserve optimistic PendingRsvp states over stale server responses
        let now_inst = Instant::now();
        self.pending_rsvps.retain(|p| p.should_retain(now_inst));
        for ev in &mut data.events {
            for p in &self.pending_rsvps {
                if p.applies_to(ev) {
                    ev.self_rsvp = p.status;
                }
            }
        }

        let new_ids: HashSet<String> = data.events.iter().map(|e| e.id.clone()).collect();
        self.cache.events.retain(|ev| {
            if new_ids.contains(&ev.id) {
                return false;
            }
            let d = ev.start_local().map(|dt| dt.date_naive()).or(ev.start_date);
            match d {
                Some(date) => date < window_start || date > window_end,
                None => false,
            }
        });
        self.cache.events.extend(data.events);
    }

    fn sync_window_for(&self, anchor: NaiveDate) -> (NaiveDate, NaiveDate) {
        match self.state.view {
            CalendarView::Schedule => (anchor - Duration::days(14), anchor + Duration::days(90)),
            CalendarView::Month => (anchor - Duration::days(35), anchor + Duration::days(45)),
            _ => (anchor - Duration::days(21), anchor + Duration::days(42)),
        }
    }

    fn trigger_sync(&mut self, force: bool) {
        if self.offline || (self.syncing && !force) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let (start, end) = self.sync_window_for(self.selected_date);
        let existing_masters = self.cache.master_recurrence.clone();
        let tx = self.bg_tx.clone();
        self.syncing = true;
        self.last_sync_started = Some(Instant::now());

        tokio::spawn(async move {
            match client
                .fetch_events_window(start, end, &existing_masters)
                .await
            {
                Ok(data) => {
                    let _ = tx.send(BgEvent::EventsLoaded {
                        window_start: start,
                        window_end: end,
                        data,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::EventsFailed(format!("{err:#}")));
                }
            }
        });
    }

    fn ensure_year_summary_loaded(&mut self, year: i32) {
        if self.offline
            || self.cache.year_summaries.contains_key(&year)
            || self.year_summary_loading.contains(&year)
        {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.year_summary_loading.insert(year);
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            match client.fetch_year_summary(year).await {
                Ok(summary) => {
                    let _ = tx.send(BgEvent::YearSummaryLoaded { year, summary });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::YearSummaryFailed {
                        year,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn trigger_primary_meta(&mut self) {
        if self.offline {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            if let Ok(meta) = client.fetch_primary_meta().await {
                let _ = tx.send(BgEvent::PrimaryMetaLoaded(meta));
            }
        });
    }

    fn trigger_startup_event_lookup(&mut self, target: String) {
        if self.offline {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let masters = self.cache.master_recurrence.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let found = if let Ok(Some(ev)) = client.fetch_event_by_id(&target, &masters).await {
                Some(ev)
            } else {
                client
                    .find_event_by_ical_uid(&target, &masters)
                    .await
                    .ok()
                    .flatten()
            };
            let _ = tx.send(BgEvent::StartupEventResolved(found.map(Box::new)));
        });
    }

    fn ensure_window_loaded(&mut self) {
        if self.offline || self.client.is_none() || self.syncing {
            return;
        }
        let needs_fetch = match self.loaded_window {
            None => true,
            Some((lo, hi)) => match self.state.view {
                CalendarView::Schedule => {
                    self.selected_date < lo + Duration::days(3)
                        || self.selected_date > hi - Duration::days(14)
                }
                _ => {
                    self.selected_date < lo + Duration::days(7)
                        || self.selected_date > hi - Duration::days(7)
                }
            },
        };
        if needs_fetch {
            self.trigger_sync(false);
        }
    }

    fn maybe_periodic_sync(&mut self) {
        if self.offline || self.poll_interval_secs == 0 || self.syncing || self.client.is_none() {
            return;
        }
        let idle_secs = self.last_interaction.elapsed().as_secs();
        let interval =
            effective_periodic_sync_interval_secs(self.poll_interval_secs, self.focused, idle_secs);
        if interval == 0 {
            return;
        }
        let elapsed = self
            .last_sync_started
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(u64::MAX);
        if elapsed >= interval {
            self.trigger_sync(false);
        }
    }

    fn maybe_focus_gain_sync(&mut self) {
        if self.offline || self.syncing || self.client.is_none() {
            return;
        }
        let elapsed = self
            .last_sync_started
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(u64::MAX);
        if elapsed >= FOCUS_SYNC_MIN_GAP_SECS {
            self.trigger_sync(false);
        }
    }

    fn maybe_idle_pin_to_today(&mut self) {
        if self.any_modal_open() || self.search_active || self.move_mode.is_some() {
            return;
        }
        if self.last_interaction.elapsed().as_secs() < IDLE_PIN_TODAY_SECS {
            return;
        }
        let today = now_local().date_naive();
        let target = if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
            && !self.state.seven_day_mode
        {
            clamp_weekday_for_5day(today)
        } else {
            today
        };
        if self.selected_date != target {
            self.selected_date = target;
            if self.state.view == CalendarView::Schedule {
                self.snap_schedule_selection_near(target);
            } else {
                self.select_default_event_for_day();
            }
            if self.selected_event_id.is_none() {
                self.pending_scroll_to_now = true;
            }
            self.scroll_to_now();
            self.ensure_window_loaded();
        }
        self.last_interaction = Instant::now();
    }

    fn check_meeting_notifications(&mut self) {
        let now_tz = now_local();
        let now_inst = Instant::now();
        let modal_is_none = !self.any_modal_open() && self.move_mode.is_none();
        let outcome = self
            .notifications
            .check(&self.cache.events, now_tz, now_inst, modal_is_none);
        if outcome.should_ring_bell {
            TerminalBadgeController::ring_bell();
        }
        if let Some(ev_id) = outcome.trigger_modal_event_id {
            self.alert_modal.open_for(ev_id);
        }
        self.badges
            .sync_badges(outcome.active_alert, outcome.countdown_mins);
    }

    fn any_modal_open(&self) -> bool {
        self.exit_modal.open
            || self.help_modal.open
            || self.login_modal.open
            || self.api_error_modal.is_open()
            || self.tz_modal.open
            || self.view_picker.open
            || self.alert_modal.open
            || self.rsvp_modal.open
            || self.event_form.open
            || self.recurring_scope.open
            || self.delete_confirm.open
            || self.move_confirm.open
            || self.work_loc_modal.open
            || self.quick_command.open
            || self.link_picker.open
            || self.details_popup.open
    }

    fn save_state(&mut self) {
        self.state.timezone = Some(active_tz().name().to_string());
        self.state.secondary_timezone = secondary_tz().map(|t| t.name().to_string());
        let _ = self.state.save(&self.paths.state_file);
    }

    fn ranked_contacts(&self) -> Vec<Contact> {
        self.contacts
            .ranked_contacts(&self.cache.events, self.selected_event())
    }

    fn work_location_for_date(&self, date: NaiveDate) -> Option<WorkLocationType> {
        self.cache
            .events
            .iter()
            .find(|ev| ev.event_type == "workingLocation" && ev.occurs_on_date(date))
            .and_then(|ev| ev.work_location.clone())
    }

    /// Apply a Primary or Secondary timezone change, handling primary/secondary swap,
    /// persisting to `state.json` & `cache.json`, and invalidating `year_summaries`.
    pub fn apply_timezone_change(&mut self, target: TimezoneTarget, chosen: Option<Tz>) {
        match target {
            TimezoneTarget::Primary => {
                if let Some(new_tz) = chosen {
                    let old_primary = active_tz();
                    let old_secondary = secondary_tz();
                    if old_secondary.is_some_and(|sec| same_timezone(sec, new_tz)) {
                        set_active_tz(new_tz);
                        set_secondary_tz(Some(old_primary));
                        self.toast = Some(Toast::info(format!(
                            "Swapped timezones: primary {} · 2nd {}",
                            new_tz.name(),
                            old_primary.name()
                        )));
                    } else {
                        set_active_tz(new_tz);
                        self.toast =
                            Some(Toast::info(format!("Timezone set to {}", new_tz.name())));
                    }
                    self.cache.user_timezone = Some(active_tz().name().to_string());
                    self.cache.secondary_timezone = secondary_tz().map(|t| t.name().to_string());
                    self.cache.year_summaries.clear();
                    self.save_state();
                    let _ = self.cache.save(&self.paths.cache_file);
                    if self.state.view == CalendarView::Year {
                        self.ensure_year_summary_loaded(self.selected_date.year());
                    }
                    self.scroll_to_now();
                    self.check_meeting_notifications();
                }
            }
            TimezoneTarget::Secondary => match chosen {
                None => {
                    set_secondary_tz(None);
                    self.cache.secondary_timezone = None;
                    self.save_state();
                    let _ = self.cache.save(&self.paths.cache_file);
                    self.toast = Some(Toast::info("Cleared secondary timezone"));
                }
                Some(new_sec) => {
                    if same_timezone(new_sec, active_tz()) {
                        set_secondary_tz(None);
                        self.cache.secondary_timezone = None;
                        self.save_state();
                        let _ = self.cache.save(&self.paths.cache_file);
                        self.toast = Some(Toast::warning(
                            "Secondary timezone matches primary — cleared",
                        ));
                    } else {
                        set_secondary_tz(Some(new_sec));
                        self.cache.secondary_timezone = Some(new_sec.name().to_string());
                        self.save_state();
                        let _ = self.cache.save(&self.paths.cache_file);
                        self.toast = Some(Toast::info(format!(
                            "Secondary timezone set to {}",
                            new_sec.name()
                        )));
                    }
                }
            },
        }
    }

    // -----------------------------------------------------------------------
    // Wave 3 Mutations: RSVP, EventForm + $EDITOR, Delete, WorkLocation
    // -----------------------------------------------------------------------

    fn dispatch_rsvp(
        &mut self,
        event_id: &str,
        status: RsvpStatus,
        scope: RsvpScope,
        note: Option<String>,
    ) {
        if self.offline {
            self.toast = Some(Toast::warning(
                "Offline mode — RSVP requires live connection",
            ));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast = Some(Toast::warning("Not signed in — press L to sign in"));
            return;
        };
        let Some(ev) = self.cache.events.iter().find(|e| e.id == event_id).cloned() else {
            return;
        };

        let base_id = ev.recurring_series_base_id();
        let min_start_ts = ev.start_local().map(|dt| dt.timestamp());

        // Collect all related master IDs sharing the same recurring_series_base_id
        let mut related_masters: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(ref mid) = ev.recurring_event_id {
            if seen.insert(mid.clone()) {
                related_masters.push(mid.clone());
            }
        }
        for cached in &self.cache.events {
            if cached.recurring_series_base_id() == base_id {
                if let Some(ref mid) = cached.recurring_event_id {
                    if seen.insert(mid.clone()) {
                        related_masters.push(mid.clone());
                    }
                }
            }
        }

        let pending = PendingRsvp {
            event_id: ev.id.clone(),
            series_base_id: base_id,
            scope,
            min_start_ts,
            status,
            in_flight: true,
            resync_queued: false,
            completed_at: None,
        };

        // Optimistically update cache immediately
        for cached in &mut self.cache.events {
            if pending.applies_to(cached) {
                cached.self_rsvp = status;
            }
        }
        self.pending_rsvps.push(pending);

        let user_email = self.cache.user_email.clone().unwrap_or_default();
        let tx = self.bg_tx.clone();
        let eid = ev.id.clone();
        self.toast = Some(Toast::info(format!("Sending RSVP ({})…", status.label())));

        tokio::spawn(async move {
            let res = client
                .rsvp_event(
                    &ev,
                    status,
                    scope,
                    note.as_deref(),
                    &related_masters,
                    &user_email,
                )
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::RsvpCompleted {
                event_id: eid,
                status,
                result: res,
            });
        });
    }

    fn trigger_rsvp_shortcut(&mut self, event_id: &str, status: RsvpStatus) {
        let Some(ev) = self.cache.events.iter().find(|e| e.id == event_id).cloned() else {
            return;
        };
        if ev.is_recurring() {
            self.rsvp_modal.open_for(&ev, status);
        } else {
            self.dispatch_rsvp(&ev.id, status, RsvpScope::ThisInstance, None);
        }
    }

    fn dispatch_save_draft(&mut self, draft: EventFormDraft) {
        if self.offline {
            self.toast = Some(Toast::warning(
                "Offline mode — saving requires live connection",
            ));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast = Some(Toast::warning("Not signed in — press L to sign in"));
            return;
        };
        let send_updates = if draft.attendees_str.trim().is_empty() {
            "none"
        } else {
            "all"
        };
        let user_email = self.cache.user_email.clone();
        let tx = self.bg_tx.clone();
        self.toast = Some(Toast::info("Saving event…"));

        tokio::spawn(async move {
            let res = client
                .save_event_draft(&draft, user_email.as_deref(), send_updates)
                .await
                .map(Box::new)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::EventSaved { result: res });
        });
    }

    fn edit_draft_in_external_editor(&mut self, draft: &mut EventFormDraft) -> Result<bool> {
        let _ = fs::create_dir_all(&self.paths.cache_dir);
        let tmp_path = self.paths.cache_dir.join("event_draft.md");
        let original_md = draft.to_markdown();
        fs::write(&tmp_path, &original_md)?;

        let res = run_external_editor(&tmp_path, self.config.editor.as_deref());
        self.needs_terminal_clear = true;
        res?;

        let edited_md = fs::read_to_string(&tmp_path)?;
        let _ = fs::remove_file(&tmp_path);
        if edited_md == original_md {
            return Ok(false);
        }
        draft.apply_markdown(&edited_md)?;
        Ok(true)
    }

    fn dispatch_delete_event(&mut self, event_id: &str, delete_series: bool) {
        if self.offline {
            self.toast = Some(Toast::warning(
                "Offline mode — delete requires live connection",
            ));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast = Some(Toast::warning("Not signed in — press L to sign in"));
            return;
        };
        let Some(ev) = self.cache.events.iter().find(|e| e.id == event_id).cloned() else {
            return;
        };

        let target_id = if delete_series {
            ev.recurring_event_id
                .clone()
                .unwrap_or_else(|| ev.id.clone())
        } else {
            ev.id.clone()
        };
        let send_updates = if other_human_attendee_count(&ev, self.cache.user_email.as_deref()) > 0
        {
            "all"
        } else {
            "none"
        };

        // Optimistically remove from cache
        if delete_series {
            let base = ev.recurring_series_base_id();
            self.cache
                .events
                .retain(|e| e.id != ev.id && e.recurring_series_base_id() != base);
        } else {
            self.cache.events.retain(|e| e.id != ev.id);
        }
        self.ensure_valid_selection();

        let tx = self.bg_tx.clone();
        self.toast = Some(Toast::info("Deleting event…"));
        tokio::spawn(async move {
            let res = client
                .delete_event(&target_id, send_updates)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::EventDeleted { result: res });
        });
    }

    fn dispatch_work_location(&mut self, date: NaiveDate, location: WorkLocationType) {
        if self.offline {
            self.toast = Some(Toast::warning(
                "Offline mode — working location requires live connection",
            ));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast = Some(Toast::warning("Not signed in — press L to sign in"));
            return;
        };

        // Optimistic cache update
        self.cache
            .events
            .retain(|e| !(e.event_type == "workingLocation" && e.occurs_on_date(date)));
        self.cache.events.push(CalendarEvent {
            id: format!("optimistic-wl-{}", date.format("%Y-%m-%d")),
            ical_uid: None,
            summary: location.badge_text(),
            description: None,
            location: None,
            start_rfc3339: None,
            end_rfc3339: None,
            start_date: Some(date),
            end_date: Some(date + Duration::days(1)),
            all_day: true,
            event_type: "workingLocation".to_string(),
            work_location: Some(location.clone()),
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: None,
            recurrence_rules: Vec::new(),
            hangout_link: None,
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
            visibility: Some("public".to_string()),
            guests_can_modify: false,
            transparency: Some("transparent".to_string()),
        });

        let tx = self.bg_tx.clone();
        self.toast = Some(Toast::info(format!(
            "Updating working location: {}…",
            location.badge_text()
        )));
        tokio::spawn(async move {
            let res = client
                .set_working_location(date, &location)
                .await
                .map(Box::new)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::WorkLocationSaved { date, result: res });
        });
    }

    // -----------------------------------------------------------------------
    // Interactive Move / Find-Time Mode (`f`)
    // -----------------------------------------------------------------------

    fn enter_move_mode(&mut self, ev: CalendarEvent) {
        if let Err(reason) = can_move_event(&ev) {
            self.toast = Some(Toast::warning(reason));
            return;
        }
        let return_view = if !self.state.view.is_time_grid() {
            let prev = self.state.view;
            self.state.view = CalendarView::Week;
            Some(prev)
        } else {
            None
        };

        if let Some(dt) = ev.start_local() {
            self.selected_date = dt.date_naive();
            if self.state.view == CalendarView::Week
                && !self.state.seven_day_mode
                && matches!(self.selected_date.weekday(), Weekday::Sat | Weekday::Sun)
            {
                self.state.seven_day_mode = true;
            }
        }

        self.move_mode = Some(MoveModeState {
            moving_event: ev,
            return_view,
            ignore_guests: false,
            all_grid_hours: false,
            freebusy_by_week: HashMap::new(),
            freebusy_loading_weeks: HashSet::new(),
            slots: Vec::new(),
            cursor_slot_idx: None,
        });

        self.ensure_move_freebusy_loaded();
        self.recompute_move_slots();
    }

    fn exit_move_mode(&mut self) {
        if let Some(mm) = self.move_mode.take() {
            if let Some(prev_view) = mm.return_view {
                self.state.view = prev_view;
            }
        }
    }

    fn ensure_move_freebusy_loaded(&mut self) {
        if self.offline {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let visible_days = visible_dates_for_grid(
            self.state.view,
            self.selected_date,
            self.state.seven_day_mode,
        );
        let Some(ref mut mm) = self.move_mode else {
            return;
        };
        let emails =
            required_other_attendee_emails(&mm.moving_event, self.cache.user_email.as_deref());
        if emails.is_empty() {
            return;
        }

        // Canonical Sunday week keys covering `visible_days`
        let mut week_keys: Vec<NaiveDate> = Vec::new();
        for d in visible_days {
            let sun = start_of_week(d, true);
            if !week_keys.contains(&sun) {
                week_keys.push(sun);
            }
        }

        for wk in week_keys {
            if mm.freebusy_by_week.contains_key(&wk) || mm.freebusy_loading_weeks.contains(&wk) {
                continue;
            }
            mm.freebusy_loading_weeks.insert(wk);
            let client_c = client.clone();
            let emails_c = emails.clone();
            let tx = self.bg_tx.clone();
            tokio::spawn(async move {
                let res = client_c
                    .fetch_freebusy(&emails_c, wk, wk + Duration::days(6))
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(BgEvent::FreeBusyLoaded {
                    week_key: wk,
                    result: res,
                });
            });
        }
    }

    fn recompute_move_slots(&mut self) {
        let visible_days = visible_dates_for_grid(
            self.state.view,
            self.selected_date,
            self.state.seven_day_mode,
        );
        let tz = active_tz();
        let rph = self.state.rows_per_hour.max(1);
        let vis_start_mins = (u32::from(self.scroll_row) * 60) / u32::from(rph);
        let vis_end_mins = ((u32::from(self.scroll_row + self.grid_body_height.max(8)) * 60)
            / u32::from(rph))
        .min(1440);

        let Some(ref mut mm) = self.move_mode else {
            return;
        };
        let (Some(orig_s), Some(orig_e)) =
            (mm.moving_event.start_local(), mm.moving_event.end_local())
        else {
            mm.slots.clear();
            mm.cursor_slot_idx = None;
            return;
        };

        let local_busy = local_busy_intervals(&self.cache.events, &mm.moving_event.id, tz);
        let mut attendee_busy = Vec::new();
        for d in &visible_days {
            let wk = start_of_week(*d, true);
            if let Some(fb) = mm.freebusy_by_week.get(&wk) {
                attendee_busy.extend(fb.attendee_busy.iter().cloned());
            }
        }

        let prev_selected_dt = mm
            .cursor_slot_idx
            .and_then(|i| mm.slots.get(i))
            .map(|s| s.start_dt);

        let slots = compute_candidate_slots(&SlotSearchParams {
            visible_days: &visible_days,
            orig_start_utc: orig_s.with_timezone(&Utc),
            orig_end_utc: orig_e.with_timezone(&Utc),
            now_utc: Utc::now(),
            tz,
            working_hours: &self.cache.working_hours,
            local_busy: &local_busy,
            attendee_busy: &attendee_busy,
            ignore_guests: mm.ignore_guests,
            all_grid_hours: mm.all_grid_hours,
            visible_grid_start_mins: vis_start_mins,
            visible_grid_end_mins: vis_end_mins,
        });

        let new_cursor = prev_selected_dt
            .and_then(|dt| slots.iter().position(|s| s.start_dt == dt))
            .or_else(|| slots.iter().position(|s| s.shortcut == Some(1)))
            .or(if slots.is_empty() { None } else { Some(0) });

        mm.slots = slots;
        mm.cursor_slot_idx = new_cursor;
        if let Some(idx) = new_cursor {
            let slot_date = mm.slots[idx].date;
            self.selected_date = slot_date;
        }
        self.ensure_move_slot_visible();
    }

    /// Scroll the time grid (with ~1 hour top padding) whenever the active Move Mode slot
    /// falls outside the visible viewport `[scroll_row, scroll_row + grid_body_height)`.
    fn ensure_move_slot_visible(&mut self) {
        let Some(slot) = self
            .move_mode
            .as_ref()
            .and_then(|mm| mm.cursor_slot_idx.and_then(|i| mm.slots.get(i)))
        else {
            return;
        };
        let rph = self.state.rows_per_hour.max(1);
        let body_h = self.grid_body_height.max(8);
        let total_rows = 24u16.saturating_mul(rph);
        let max_scroll = total_rows.saturating_sub(body_h);
        let slot_top = ((u32::from(rph) * slot.start_mins) / 60) as u16;
        let slot_bot = ((u32::from(rph) * slot.end_mins).div_ceil(60) as u16)
            .max(slot_top.saturating_add(1))
            .min(total_rows);

        if slot_top < self.scroll_row || slot_bot > self.scroll_row.saturating_add(body_h) {
            self.scroll_row = slot_top.saturating_sub(rph).min(max_scroll);
        }
    }

    fn handle_move_mode_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('f') => {
                self.exit_move_mode();
            }
            KeyCode::Char('?') => {
                self.help_modal.toggle();
            }
            KeyCode::Char(c @ '1'..='9') => {
                let target_num = c as u8 - b'0';
                let chosen = self.move_mode.as_ref().and_then(|mm| {
                    mm.slots
                        .iter()
                        .find(|s| s.shortcut == Some(target_num))
                        .cloned()
                });
                if let Some(slot) = chosen {
                    self.request_execute_move(slot);
                }
            }
            KeyCode::Enter => {
                let chosen = self
                    .move_mode
                    .as_ref()
                    .and_then(|mm| mm.cursor_slot_idx.and_then(|i| mm.slots.get(i)).cloned());
                if let Some(slot) = chosen {
                    self.request_execute_move(slot);
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(ref mut mm) = self.move_mode {
                    if !mm.slots.is_empty() {
                        let next = mm
                            .cursor_slot_idx
                            .map(|i| (i + 1) % mm.slots.len())
                            .unwrap_or(0);
                        mm.cursor_slot_idx = Some(next);
                        self.selected_date = mm.slots[next].date;
                    }
                }
                self.ensure_move_slot_visible();
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(ref mut mm) = self.move_mode {
                    if !mm.slots.is_empty() {
                        let prev = mm
                            .cursor_slot_idx
                            .map(|i| (i + mm.slots.len() - 1) % mm.slots.len())
                            .unwrap_or(0);
                        mm.cursor_slot_idx = Some(prev);
                        self.selected_date = mm.slots[prev].date;
                    }
                }
                self.ensure_move_slot_visible();
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.move_slot_horizontal(-1);
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.move_slot_horizontal(1);
            }
            KeyCode::Char('<') => {
                self.move_period(-1);
                self.ensure_move_freebusy_loaded();
                self.recompute_move_slots();
            }
            KeyCode::Char('>') => {
                self.move_period(1);
                self.ensure_move_freebusy_loaded();
                self.recompute_move_slots();
            }
            KeyCode::Char('t') => {
                let today = now_local().date_naive();
                self.selected_date =
                    if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
                        clamp_weekday_for_5day(today)
                    } else {
                        today
                    };
                self.scroll_to_now();
                self.ensure_window_loaded();
                self.ensure_move_freebusy_loaded();
                self.recompute_move_slots();
            }
            KeyCode::Char('W') => {
                self.state.seven_day_mode = !self.state.seven_day_mode;
                if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
                    self.selected_date = clamp_weekday_for_5day(self.selected_date);
                }
                self.save_state();
                self.ensure_move_freebusy_loaded();
                self.recompute_move_slots();
            }
            KeyCode::Char('i') => {
                if let Some(ref mut mm) = self.move_mode {
                    mm.ignore_guests = !mm.ignore_guests;
                }
                self.recompute_move_slots();
            }
            KeyCode::Char('w') => {
                if let Some(ref mut mm) = self.move_mode {
                    mm.all_grid_hours = !mm.all_grid_hours;
                }
                self.recompute_move_slots();
            }
            KeyCode::Char('d') if ctrl => {
                let step = self.state.rows_per_hour.saturating_mul(3);
                let max_s = 24u16
                    .saturating_mul(self.state.rows_per_hour)
                    .saturating_sub(self.grid_body_height.max(1));
                self.scroll_row = self.scroll_row.saturating_add(step).min(max_s);
                if self.move_mode.as_ref().is_some_and(|m| m.all_grid_hours) {
                    self.recompute_move_slots();
                }
            }
            KeyCode::Char('u') if ctrl => {
                let step = self.state.rows_per_hour.saturating_mul(3);
                self.scroll_row = self.scroll_row.saturating_sub(step);
                if self.move_mode.as_ref().is_some_and(|m| m.all_grid_hours) {
                    self.recompute_move_slots();
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                let step = self.state.rows_per_hour;
                let max_s = 24u16
                    .saturating_mul(self.state.rows_per_hour)
                    .saturating_sub(self.grid_body_height.max(1));
                self.scroll_row = self.scroll_row.saturating_add(step).min(max_s);
                if self.move_mode.as_ref().is_some_and(|m| m.all_grid_hours) {
                    self.recompute_move_slots();
                }
            }
            KeyCode::Char('-') => {
                let step = self.state.rows_per_hour;
                self.scroll_row = self.scroll_row.saturating_sub(step);
                if self.move_mode.as_ref().is_some_and(|m| m.all_grid_hours) {
                    self.recompute_move_slots();
                }
            }
            _ => {}
        }
    }

    fn move_slot_horizontal(&mut self, dir: i32) {
        let Some(ref mut mm) = self.move_mode else {
            return;
        };
        let cur = mm
            .cursor_slot_idx
            .and_then(|i| mm.slots.get(i))
            .map(|s| (s.date, s.start_mins))
            .unwrap_or((self.selected_date, 540));

        let best = if dir > 0 {
            mm.slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.date > cur.0)
                .min_by_key(|(_, s)| (s.date, s.start_mins.abs_diff(cur.1)))
                .map(|(i, _)| i)
        } else {
            mm.slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.date < cur.0)
                .max_by_key(|(_, s)| (s.date, std::cmp::Reverse(s.start_mins.abs_diff(cur.1))))
                .map(|(i, _)| i)
        };

        if let Some(idx) = best {
            mm.cursor_slot_idx = Some(idx);
            self.selected_date = mm.slots[idx].date;
            self.ensure_move_slot_visible();
        } else {
            self.move_period(dir);
            self.ensure_move_freebusy_loaded();
            self.recompute_move_slots();
        }
    }

    fn scroll_grid_to_minute(&mut self, start_mins: u32) {
        let rph = self.state.rows_per_hour;
        let top_row = ((u32::from(rph) * start_mins) / 60) as u16;
        let body_h = self.grid_body_height.max(8);
        let max_scroll = 24u16.saturating_mul(rph).saturating_sub(body_h);
        if top_row < self.scroll_row {
            self.scroll_row = top_row.saturating_sub(rph).min(max_scroll);
        } else if top_row >= self.scroll_row + body_h.saturating_sub(2) {
            self.scroll_row = top_row.saturating_sub(body_h / 3).min(max_scroll);
        }
    }

    fn request_execute_move(&mut self, slot: CandidateSlot) {
        let Some(ref mm) = self.move_mode else {
            return;
        };
        let ev = mm.moving_event.clone();
        let guest_count = other_human_attendee_count(&ev, self.cache.user_email.as_deref());
        if guest_count == 0 {
            self.execute_move_now(&ev.id, slot, false);
        } else {
            self.move_confirm.open_for(&ev, slot, guest_count);
        }
    }

    fn execute_move_now(&mut self, event_id: &str, slot: CandidateSlot, notify_guests: bool) {
        self.exit_move_mode();
        if self.offline {
            self.toast = Some(Toast::warning(
                "Offline mode — moving requires live connection",
            ));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast = Some(Toast::warning("Not signed in — press L to sign in"));
            return;
        };

        let tz = active_tz();
        let new_start_rfc = slot.start_dt.with_timezone(&tz).to_rfc3339();
        let new_end_rfc = slot.end_dt.with_timezone(&tz).to_rfc3339();
        let tz_name = tz.name().to_string();
        let send_updates = if notify_guests { "all" } else { "none" };

        // Optimistically update cache
        if let Some(ev) = self.cache.events.iter_mut().find(|e| e.id == event_id) {
            ev.start_rfc3339 = Some(new_start_rfc.clone());
            ev.end_rfc3339 = Some(new_end_rfc.clone());
        }
        self.selected_date = slot.date;
        self.selected_event_id = Some(event_id.to_string());
        self.scroll_to_selected_event();

        let tx = self.bg_tx.clone();
        let eid = event_id.to_string();
        self.toast = Some(Toast::info("Moving event…"));
        tokio::spawn(async move {
            let res = client
                .move_event(&eid, &new_start_rfc, &new_end_rfc, &tz_name, send_updates)
                .await
                .map(Box::new)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::EventMoved { result: res });
        });
    }

    fn build_move_status_text(&self) -> Option<String> {
        let mm = self.move_mode.as_ref()?;
        let mut s = format!("MOVE '{}'", mm.moving_event.summary);
        if let Some(slot) = mm.cursor_slot_idx.and_then(|i| mm.slots.get(i)) {
            let tag = slot.shortcut.map(|n| format!("[{n}] ")).unwrap_or_default();
            s.push_str(&format!(
                " → {tag}{} {:02}:{:02}–{:02}:{:02}",
                slot.date.format("%a %b %-d"),
                slot.start_mins / 60,
                slot.start_mins % 60,
                (slot.end_mins / 60) % 24,
                slot.end_mins % 60
            ));
        } else if !mm.freebusy_loading_weeks.is_empty() {
            s.push_str(&format!(
                "  {} checking guest availability…",
                icons::spinner_frame(self.spinner_tick)
            ));
        } else {
            s.push_str("  (no free slots in visible window — </> or w)");
        }
        if mm.ignore_guests {
            s.push_str("  [My cal only]");
        }
        if mm.all_grid_hours {
            s.push_str("  [All hours]");
        }
        let unavail: usize = mm
            .freebusy_by_week
            .values()
            .map(|fb| fb.unavailable_count)
            .max()
            .unwrap_or(0);
        if unavail > 0 && !mm.ignore_guests {
            s.push_str(&format!("  ({unavail} cal unavailable)"));
        }
        Some(s)
    }

    fn calendar_api_tz(&self) -> Option<Tz> {
        self.cache.timezone.as_deref().and_then(parse_tz)
    }

    fn filtered_events(&self) -> Vec<&CalendarEvent> {
        filter_events(
            &self.cache.events,
            self.state.show_declined,
            &self.search_query,
        )
    }

    fn selectable_events_on_date(&self, date: NaiveDate) -> Vec<&CalendarEvent> {
        let filtered = self.filtered_events();
        selectable_events_from(&filtered, date)
    }

    fn selected_event(&self) -> Option<&CalendarEvent> {
        let id = self.selected_event_id.as_deref()?;
        self.cache.events.iter().find(|e| e.id == id)
    }

    fn ensure_valid_selection(&mut self) {
        if self.state.view == CalendarView::Schedule {
            let flat = self.schedule_flat_events();
            if let Some(ref cur) = self.selected_event_id {
                if flat
                    .iter()
                    .any(|(d, id)| *d == self.selected_date && id == cur)
                {
                    return;
                }
            }
            self.snap_schedule_selection_near(self.selected_date);
            return;
        }
        let day_ids: Vec<String> = self
            .selectable_events_on_date(self.selected_date)
            .into_iter()
            .map(|e| e.id.clone())
            .collect();
        if let Some(ref cur) = self.selected_event_id {
            if day_ids.contains(cur) {
                return;
            }
        }
        self.select_default_event_for_day();
    }

    fn select_default_event_for_day(&mut self) {
        let day_events = self.selectable_events_on_date(self.selected_date);
        if day_events.is_empty() {
            self.selected_event_id = None;
            return;
        }
        let today = now_local().date_naive();
        if self.selected_date == today {
            let now = now_local();
            if let Some(ev) = day_events
                .iter()
                .find(|ev| !ev.is_all_day_banner() && ev.end_local().is_some_and(|e| e >= now))
            {
                self.selected_event_id = Some(ev.id.clone());
                return;
            }
        }
        self.selected_event_id = Some(day_events[0].id.clone());
    }

    fn schedule_flat_events(&self) -> Vec<(NaiveDate, String)> {
        let filtered = self.filtered_events();
        let groups = build_schedule_days(
            &filtered,
            &self.cache.events,
            self.loaded_window,
            self.synced_window,
            self.selected_date,
        );
        let mut out = Vec::new();
        for g in groups {
            for ev in g.events {
                out.push((g.date, ev.id.clone()));
            }
        }
        out
    }

    fn snap_schedule_selection_near(&mut self, anchor: NaiveDate) {
        let flat = self.schedule_flat_events();
        if flat.is_empty() {
            self.selected_event_id = None;
            return;
        }
        let target = flat
            .iter()
            .find(|(d, _)| *d >= anchor)
            .or_else(|| flat.last())
            .cloned();
        if let Some((d, id)) = target {
            self.selected_date = d;
            self.selected_event_id = Some(id);
        }
    }

    fn focus_cached_event(&mut self, id_or_uid: &str) -> bool {
        let found = self
            .cache
            .events
            .iter()
            .find(|ev| ev.id == id_or_uid || ev.ical_uid.as_deref() == Some(id_or_uid))
            .cloned();
        let Some(ev) = found else {
            return false;
        };
        if let Some(dt) = ev.start_local() {
            self.selected_date = dt.date_naive();
        } else if let Some(sd) = ev.start_date {
            self.selected_date = sd;
        }
        if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
            && !self.state.seven_day_mode
            && matches!(self.selected_date.weekday(), Weekday::Sat | Weekday::Sun)
        {
            self.state.seven_day_mode = true;
        }
        self.selected_event_id = Some(ev.id.clone());
        self.scroll_to_selected_event();
        true
    }

    fn scroll_to_now(&mut self) {
        let now = now_local();
        let now_mins = now.hour() * 60 + now.minute();
        let rph = self.state.rows_per_hour;
        let max_scroll = 24u16
            .saturating_mul(rph)
            .saturating_sub(self.grid_body_height.max(1));

        // Anchor to default morning 08:00 when `now` fits inside the morning-onward viewport,
        // otherwise keep `now` comfortably visible with ~2h lead above.
        let eight_am_row = 8u16.saturating_mul(rph);
        let now_row = ((u32::from(rph) * now_mins) / 60) as u16;
        let mut target_row = if now_row >= eight_am_row
            && now_row < eight_am_row.saturating_add(self.grid_body_height.saturating_sub(rph))
        {
            eight_am_row
        } else {
            now_row.saturating_sub(rph.saturating_mul(2))
        };

        // Smooth 08:00 -> 08:30 shift when no visible events occupy 08:00..08:30 and `now` is later.
        if target_row == eight_am_row && now_mins >= 8 * 60 + 30 && rph >= 2 {
            let visible_dates = visible_dates_for_grid(
                self.state.view,
                self.selected_date,
                self.state.seven_day_mode,
            );
            let has_early_8_event = self.cache.events.iter().any(|ev| {
                if ev.event_type == "workingLocation" || ev.is_all_day_banner() {
                    return false;
                }
                if !self.state.show_declined && ev.self_rsvp == RsvpStatus::Declined {
                    return false;
                }
                visible_dates.iter().any(|&d| {
                    ev.occurs_on_date(d) && {
                        let s = ev.start_minutes(d);
                        let e = ev.end_minutes(d);
                        s < 8 * 60 + 30 && e > 8 * 60
                    }
                })
            });
            if !has_early_8_event {
                target_row = eight_am_row.saturating_add(rph / 2);
            }
        }

        self.scroll_row = target_row.min(max_scroll);
    }

    fn scroll_to_selected_event(&mut self) {
        let Some(ev) = self.selected_event().cloned() else {
            return;
        };
        if ev.is_all_day_banner() {
            return;
        }
        let start_min = ev.start_minutes(self.selected_date);
        self.scroll_grid_to_minute(start_min);
    }

    fn open_external_url(&mut self, url: &str) {
        match open_url(url, self.config.open_command.as_deref()) {
            OpenUrlStatus::Opened { .. } => {
                self.toast = Some(Toast::info("Opened link in browser"));
            }
            OpenUrlStatus::Fallback { reason, .. } => {
                self.toast = Some(Toast::warning(reason));
            }
        }
    }

    fn format_last_synced(&self) -> Option<String> {
        let ts = self.last_synced_at?;
        let secs = (Utc::now() - ts).num_seconds().max(0);
        if secs < 60 {
            Some(format!("{secs}s ago"))
        } else if secs < 3600 {
            Some(format!("{}m ago", secs / 60))
        } else {
            Some(format!("{}h ago", secs / 3600))
        }
    }

    fn draw_frame(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
        let theme_mode = self.theme_watcher.poll();
        self.hyperlinks.clear();

        let last_synced_label = self.format_last_synced();
        let calendar_api_tz = self.calendar_api_tz();
        let move_status = self.build_move_status_text();
        let visible_events = filter_events(
            &self.cache.events,
            self.state.show_declined,
            &self.search_query,
        );
        let day_events = selectable_events_from(&visible_events, self.selected_date);
        let selected_event = self
            .selected_event_id
            .as_deref()
            .and_then(|id| self.cache.events.iter().find(|e| e.id == id));
        let alert_modal_event = self
            .alert_modal
            .event_id
            .as_deref()
            .and_then(|id| self.cache.events.iter().find(|e| e.id == id));

        let schedule_days = if self.state.view == CalendarView::Schedule {
            build_schedule_days(
                &visible_events,
                &self.cache.events,
                self.loaded_window,
                self.synced_window,
                self.selected_date,
            )
        } else {
            Vec::new()
        };

        let today = now_local().date_naive();
        let grid_dates = visible_dates_for_grid(
            self.state.view,
            self.selected_date,
            self.state.seven_day_mode,
        );
        let mut conflicting_by_date: HashMap<NaiveDate, HashSet<String>> = HashMap::new();
        for &d in &grid_dates {
            conflicting_by_date.insert(d, compute_conflicting_ids(&self.cache.events, d));
        }
        for group in &schedule_days {
            conflicting_by_date
                .entry(group.date)
                .or_insert_with(|| compute_conflicting_ids(&self.cache.events, group.date));
        }
        conflicting_by_date
            .entry(today)
            .or_insert_with(|| compute_conflicting_ids(&self.cache.events, today));
        conflicting_by_date
            .entry(self.selected_date)
            .or_insert_with(|| compute_conflicting_ids(&self.cache.events, self.selected_date));

        let today_work_location: Option<WorkLocationType> = self
            .cache
            .events
            .iter()
            .find(|ev| ev.event_type == "workingLocation" && ev.occurs_on_date(today))
            .and_then(|ev| ev.work_location.clone());

        let today_count = visible_events
            .iter()
            .filter(|ev| ev.event_type != "workingLocation" && ev.occurs_on_date(today))
            .count();

        let wk_start = start_of_week(self.selected_date, self.state.seven_day_mode);
        let wk_len = if self.state.seven_day_mode { 7 } else { 5 };
        let wk_dates: Vec<NaiveDate> = (0..wk_len).map(|i| wk_start + Duration::days(i)).collect();
        let week_count = visible_events
            .iter()
            .filter(|ev| {
                ev.event_type != "workingLocation" && wk_dates.iter().any(|&d| ev.occurs_on_date(d))
            })
            .count();

        let needs_rsvp_count = self
            .cache
            .events
            .iter()
            .filter(|ev| ev.needs_rsvp())
            .count();
        let conflicts_today = conflicting_by_date
            .get(&today)
            .map(HashSet::len)
            .unwrap_or(0);

        let now_tz = now_local();
        let now_inst = Instant::now();
        let alert_banner = self
            .notifications
            .active_starting_banner_event(&self.cache.events, now_tz, now_inst)
            .map(|(ev, diff)| NotificationState::format_banner_text(ev, diff));

        let next_meeting_text =
            upcoming_meeting_countdown_minutes(&self.cache.events, now_tz).map(|(ev, mins)| {
                if mins <= 0 {
                    format!("{} (now)", ev.summary)
                } else if mins < 60 {
                    format!("{} in {mins}m", ev.summary)
                } else {
                    format!("{} in {}h{}m", ev.summary, mins / 60, mins % 60)
                }
            });

        let move_overlay = self.move_mode.as_ref().map(|mm| MoveOverlayProps {
            moving_event_id: &mm.moving_event.id,
            moving_event_summary: &mm.moving_event.summary,
            slots: &mm.slots,
            cursor_slot_idx: mm.cursor_slot_idx,
        });

        let loading_year_summary = self
            .year_summary_loading
            .contains(&self.selected_date.year());

        let year_summaries = &self.cache.year_summaries;
        let synced_win = self.synced_window.or(self.loaded_window);
        let search_non_empty = !self.search_query.trim().is_empty();
        let show_declined = self.state.show_declined;
        let visible_ref = &visible_events;

        let year_summary_fn = |d: NaiveDate| -> YearDaySummary {
            compute_year_day_summary(
                d,
                visible_ref,
                year_summaries,
                synced_win,
                search_non_empty,
                show_declined,
            )
        };

        let ctx = RenderContext {
            view: self.state.view,
            selected_date: self.selected_date,
            seven_day_mode: self.state.seven_day_mode,
            show_declined: self.state.show_declined,
            schedule_cozy: self.state.schedule_cozy,
            rows_per_hour: self.state.rows_per_hour,
            scroll_row: self.scroll_row,
            schedule_scroll: &self.schedule_scroll,
            visible_events: &visible_events,
            all_events: &self.cache.events,
            day_events: &day_events,
            schedule_days: &schedule_days,
            selected_event,
            moving_event: self.move_mode.as_ref().map(|mm| &mm.moving_event),
            alert_modal_event,
            working_hours: &self.cache.working_hours,
            conflicting_by_date: &conflicting_by_date,
            today_work_location: today_work_location.as_ref(),
            alert_banner: alert_banner.as_deref(),
            move_overlay,
            move_status,
            syncing: self.syncing,
            loading_year_summary,
            spinner_tick: self.spinner_tick,
            last_synced_label: last_synced_label.as_deref(),
            offline: self.offline,
            today_count,
            week_count,
            needs_rsvp_count,
            conflicts_today,
            next_meeting_text,
            search_active: self.search_active,
            search_query: &self.search_query,
            toast: self.toast.as_ref(),
            calendar_api_tz,
            cursor_visible: self.cursor_visible,
        };

        let mut render_out = crate::ui::RenderOutput::default();
        let completed = terminal.draw(|frame| {
            let area = frame.area();
            let mut modals = ModalBundle {
                details_popup: &mut self.details_popup,
                view_picker: &self.view_picker,
                tz_modal: &self.tz_modal,
                alert_modal: &mut self.alert_modal,
                rsvp_modal: &mut self.rsvp_modal,
                event_form: &mut self.event_form,
                recurring_scope: &self.recurring_scope,
                delete_confirm: &self.delete_confirm,
                move_confirm: &self.move_confirm,
                work_loc_modal: &mut self.work_loc_modal,
                quick_command: &mut self.quick_command,
                link_picker: &mut self.link_picker,
                api_error_modal: &self.api_error_modal,
                login_modal: &self.login_modal,
                help_modal: &mut self.help_modal,
                exit_modal: &self.exit_modal,
            };
            render_out = render_app(
                area,
                frame.buffer_mut(),
                &ctx,
                year_summary_fn,
                &mut modals,
                &mut self.hyperlinks,
            );
            if theme_mode == ThemeMode::Light {
                theme::remap_buffer_to_latte(frame.buffer_mut());
            }
            if let Some((cx, cy)) = render_out.cursor_pos {
                frame.set_cursor_position((cx, cy));
            }
        })?;

        if render_out.grid_body_height > 0 {
            self.grid_body_height = render_out.grid_body_height;
            if self.pending_scroll_to_now && self.state.view.is_time_grid() {
                self.pending_scroll_to_now = false;
                let prev_scroll = self.scroll_row;
                self.scroll_to_now();
                if self.scroll_row != prev_scroll {
                    return self.draw_frame(terminal);
                }
            }
        }

        let mut stdout = io::stdout();
        let _ = emit_osc8_overlay_with_cursor(
            &mut stdout,
            completed.buffer,
            &self.hyperlinks,
            render_out.cursor_pos,
        );

        Ok(())
    }

    async fn handle_key(&mut self, key: KeyEvent) -> Option<AppExit> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Some(AppExit::Quit);
        }

        // 1. ExitModal
        if self.exit_modal.open {
            match self.exit_modal.handle_key(key) {
                ExitAction::Quit => return Some(AppExit::Quit),
                ExitAction::Restart => return Some(AppExit::Restart),
                ExitAction::Cancel | ExitAction::None => return None,
            }
        }

        // 2. HelpModal
        if self.help_modal.open {
            self.help_modal.handle_key(key);
            return None;
        }

        // 3. LoginModal
        if self.login_modal.open {
            let action = self.login_modal.handle_key(key);
            self.handle_login_action(action).await;
            return None;
        }

        // 4. ApiErrorModal
        if self.api_error_modal.is_open() {
            match self.api_error_modal.handle_key(key) {
                ApiErrorAction::OpenUrl(url) => self.open_external_url(&url),
                ApiErrorAction::Retry => self.trigger_sync(true),
                ApiErrorAction::OpenLogin => {
                    self.open_login_wizard();
                    if self.login_modal.step == crate::ui::login::LoginStep::Authorize {
                        self.start_login_task();
                    }
                }
                ApiErrorAction::Close | ApiErrorAction::None => {}
            }
            return None;
        }

        // 4b. LinkPickerModal
        if self.link_picker.open {
            match self.link_picker.handle_key(key) {
                LinkPickerAction::Open(url) => self.dispatch_cross_dash_url(&url, false, false),
                LinkPickerAction::OpenNewTab(url) => {
                    self.dispatch_cross_dash_url(&url, true, false)
                }
                LinkPickerAction::OpenInBrowser(url) => {
                    self.dispatch_cross_dash_url(&url, false, true)
                }
                LinkPickerAction::Copy(url) => {
                    let _ = copy_to_clipboard(&url);
                    self.toast = Some(Toast::success(format!("Copied: {url}")));
                }
                LinkPickerAction::Close | LinkPickerAction::None => {}
            }
            return None;
        }

        // 4c. QuickCommandModal (`q`)
        if self.quick_command.open {
            let contacts = self.ranked_contacts();
            match self.quick_command.handle_key(key, &contacts) {
                QuickCommandAction::SubmitPrompt {
                    request_id,
                    prompt_text,
                } => self.spawn_nl_plan(request_id, prompt_text),
                QuickCommandAction::ExecutePlan {
                    actions,
                    notify_guests,
                } => self.spawn_nl_execution(actions, notify_guests),
                QuickCommandAction::OpenInEventForm(draft) => {
                    self.event_form.open_with_draft(*draft);
                }
                QuickCommandAction::Close | QuickCommandAction::None => {}
            }
            return None;
        }

        // 5. MoveConfirmModal
        if self.move_confirm.open {
            match self.move_confirm.handle_key(key) {
                MoveConfirmAction::Execute {
                    event_id,
                    slot,
                    notify_guests,
                } => self.execute_move_now(&event_id, slot, notify_guests),
                MoveConfirmAction::Cancel | MoveConfirmAction::None => {}
            }
            return None;
        }

        // 6. DeleteConfirmModal
        if self.delete_confirm.open {
            if let DeleteConfirmAction::Confirm {
                event_id,
                delete_series,
            } = self.delete_confirm.handle_key(key)
            {
                self.dispatch_delete_event(&event_id, delete_series);
            }
            return None;
        }

        // 7. RecurringScopeModal
        if self.recurring_scope.open {
            if let RecurringScopeAction::Confirm {
                kind,
                event_id,
                all_events,
            } = self.recurring_scope.handle_key(key)
            {
                if let Some(ev) = self.cache.events.iter().find(|e| e.id == event_id).cloned() {
                    match kind {
                        RecurringOpKind::Edit => {
                            let draft = EventFormDraft::from_event(&ev, all_events);
                            self.event_form.open_with_draft(draft);
                        }
                        RecurringOpKind::Delete => {
                            self.delete_confirm.open_for(&ev, all_events);
                        }
                    }
                }
            }
            return None;
        }

        // 8. WorkLocationModal
        if self.work_loc_modal.open {
            if let WorkLocationAction::Submit { date, location } =
                self.work_loc_modal.handle_key(key)
            {
                self.dispatch_work_location(date, location);
            }
            return None;
        }

        // 9. EventFormModal
        if self.event_form.open {
            let contacts = self.ranked_contacts();
            match self.event_form.handle_key(key, &contacts) {
                EventFormAction::Submit(draft) => self.dispatch_save_draft(*draft),
                EventFormAction::OpenInEditor(mut draft) => {
                    match self.edit_draft_in_external_editor(&mut draft) {
                        Ok(changed) => {
                            self.event_form.draft = *draft;
                            self.event_form.sync_inputs_from_draft();
                            if changed {
                                self.toast = Some(Toast::info("Updated draft from $EDITOR"));
                            }
                        }
                        Err(err) => {
                            self.event_form.error = Some(format!("Editor error: {err:#}"));
                        }
                    }
                }
                EventFormAction::Close | EventFormAction::None => {}
            }
            return None;
        }

        // 10. RecurringRsvpModal
        if self.rsvp_modal.open {
            let contacts = self.ranked_contacts();
            if let RecurringRsvpAction::Submit {
                event_id,
                status,
                scope,
                note,
            } = self.rsvp_modal.handle_key(key, &contacts)
            {
                self.dispatch_rsvp(&event_id, status, scope, note);
            }
            return None;
        }

        // 11. TimezoneModal
        if self.tz_modal.open {
            let cal_tz = self.calendar_api_tz();
            if let TimezoneModalAction::Apply(target, chosen) =
                self.tz_modal.handle_key(key, cal_tz)
            {
                self.apply_timezone_change(target, chosen);
            }
            return None;
        }

        // 12. ViewPickerModal
        if self.view_picker.open {
            if let ViewPickerAction::Select(new_view) = self.view_picker.handle_key(key) {
                self.switch_view(new_view);
            }
            return None;
        }

        // 13. MeetingStartAlertModal
        if self.alert_modal.open {
            let alert_ev_id = self.alert_modal.event_id.clone();
            match self.alert_modal.handle_key(key) {
                MeetingStartAlertAction::JoinMeet => {
                    if let Some(ref id) = alert_ev_id {
                        self.notifications.dismiss(id);
                        let url = self
                            .cache
                            .events
                            .iter()
                            .find(|e| e.id == *id)
                            .and_then(|e| e.hangout_link.clone().or_else(|| e.html_link.clone()));
                        if let Some(u) = url {
                            self.open_external_url(&u);
                        } else {
                            self.toast = Some(Toast::info("No Meet or calendar link for event"));
                        }
                    }
                }
                MeetingStartAlertAction::OpenMap => {
                    if let Some(ref id) = alert_ev_id {
                        let url = self
                            .cache
                            .events
                            .iter()
                            .find(|e| e.id == *id)
                            .and_then(|e| e.primary_location_maps_link().map(|(_, u)| u));
                        if let Some(u) = url {
                            self.open_external_url(&u);
                        } else {
                            self.toast = Some(Toast::info("Event has no physical location"));
                        }
                    }
                }
                MeetingStartAlertAction::OpenLinks => {
                    if let Some(ref id) = alert_ev_id {
                        if let Some(ev) = self.cache.events.iter().find(|e| e.id == *id).cloned() {
                            self.open_link_picker_for_event(&ev);
                        }
                    }
                }
                MeetingStartAlertAction::Rsvp(st) => {
                    if let Some(ref id) = alert_ev_id {
                        self.notifications.dismiss(id);
                        self.trigger_rsvp_shortcut(id, st);
                    }
                }
                MeetingStartAlertAction::OpenRecurringRsvp => {
                    if let Some(ref id) = alert_ev_id {
                        if let Some(ev) = self.cache.events.iter().find(|e| e.id == *id).cloned() {
                            self.rsvp_modal.open_for(&ev, ev.self_rsvp);
                        }
                    }
                }
                MeetingStartAlertAction::Snooze5m => {
                    if let Some(ref id) = alert_ev_id {
                        self.notifications.snooze_5m(id, Instant::now());
                        self.toast = Some(Toast::info("Snoozed meeting alert for 5m"));
                    }
                }
                MeetingStartAlertAction::Dismiss => {
                    if let Some(ref id) = alert_ev_id {
                        self.notifications.dismiss(id);
                    }
                }
                MeetingStartAlertAction::None => {}
            }
            return None;
        }

        // 14. EventDetailsPopup
        if self.details_popup.open {
            match self.details_popup.handle_key(key) {
                EventDetailsAction::JoinMeet => self.action_join_meet_selected(),
                EventDetailsAction::OpenMap => self.action_open_map(),
                EventDetailsAction::OpenWebLink => self.action_open_link_picker(),
                EventDetailsAction::Rsvp(st) => {
                    if let Some(id) = self.selected_event_id.clone() {
                        self.trigger_rsvp_shortcut(&id, st);
                    }
                }
                EventDetailsAction::OpenRecurringRsvp => {
                    if let Some(ev) = self.selected_event().cloned() {
                        self.rsvp_modal.open_for(&ev, ev.self_rsvp);
                    }
                }
                EventDetailsAction::Edit => self.action_edit_selected(),
                EventDetailsAction::Move => {
                    if let Some(ev) = self.selected_event().cloned() {
                        self.enter_move_mode(ev);
                    }
                }
                EventDetailsAction::Close | EventDetailsAction::None => {}
            }
            return None;
        }

        // 15. Interactive Move Mode
        if self.move_mode.is_some() {
            self.handle_move_mode_key(key);
            return None;
        }

        // 16. Search input mode
        if self.search_active {
            match key.code {
                KeyCode::Esc => {
                    self.search_query.clear();
                    self.search_active = false;
                    self.ensure_valid_selection();
                }
                KeyCode::Enter => {
                    self.search_active = false;
                    self.ensure_valid_selection();
                }
                KeyCode::Backspace => {
                    self.search_query.pop();
                    self.ensure_valid_selection();
                }
                KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    self.search_query.push(c);
                    self.ensure_valid_selection();
                }
                _ => {}
            }
            return None;
        }

        // 17. Normal mode
        match key.code {
            KeyCode::Char('?') => self.help_modal.toggle(),
            KeyCode::Esc => {
                if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.ensure_valid_selection();
                } else {
                    self.exit_modal.open();
                }
            }
            KeyCode::Char('q') => self.quick_command.open(),
            KeyCode::Char('Q') => self.exit_modal.open(),
            KeyCode::Char('/') => self.search_active = true,
            KeyCode::Char('v') => self.view_picker.open_with_current(self.state.view),
            KeyCode::Char('z') => {
                let cal_tz = self.calendar_api_tz();
                self.tz_modal.open_for(TimezoneTarget::Primary, cal_tz);
            }
            KeyCode::Char('Z') => {
                let cal_tz = self.calendar_api_tz();
                self.tz_modal.open_for(TimezoneTarget::Secondary, cal_tz);
            }
            // Authoring & Mutations
            KeyCode::Char('a') => {
                let draft = EventFormDraft::new_for_date(self.selected_date, false);
                self.event_form.open_with_draft(draft);
            }
            KeyCode::Char('A') => {
                let draft = EventFormDraft::new_for_date(self.selected_date, true);
                self.event_form.open_with_draft(draft);
            }
            KeyCode::Char('X') => {
                let draft = EventFormDraft::new_ooo_for_date(self.selected_date);
                self.event_form.open_with_draft(draft);
            }
            KeyCode::Char('e') => self.action_edit_selected(),
            KeyCode::Char('E') => self.action_edit_selected_in_editor(),
            KeyCode::Char('d') if ctrl => match self.state.view {
                CalendarView::Schedule => self.schedule_move_event(10),
                _ => {
                    let step = (self.grid_body_height / 2).max(4);
                    let max_scroll = 24u16
                        .saturating_mul(self.state.rows_per_hour)
                        .saturating_sub(self.grid_body_height.max(1));
                    self.scroll_row = self.scroll_row.saturating_add(step).min(max_scroll);
                }
            },
            KeyCode::Char('d') => self.action_delete_selected(),
            KeyCode::Char('w') => {
                let existing = self.work_location_for_date(self.selected_date);
                self.work_loc_modal.open_for(
                    self.selected_date,
                    existing.as_ref(),
                    self.config.preferred_location.as_deref(),
                );
            }
            KeyCode::Char('f') => {
                if let Some(ev) = self.selected_event().cloned() {
                    self.enter_move_mode(ev);
                } else {
                    self.toast = Some(Toast::info("No event selected to move"));
                }
            }
            KeyCode::Char('y') => {
                if let Some(id) = self.selected_event_id.clone() {
                    self.trigger_rsvp_shortcut(&id, RsvpStatus::Accepted);
                }
            }
            KeyCode::Char('m') => {
                if let Some(id) = self.selected_event_id.clone() {
                    self.trigger_rsvp_shortcut(&id, RsvpStatus::Tentative);
                }
            }
            KeyCode::Char('n') => {
                if let Some(id) = self.selected_event_id.clone() {
                    self.trigger_rsvp_shortcut(&id, RsvpStatus::Declined);
                }
            }
            KeyCode::Char('r') => {
                if let Some(ev) = self.selected_event().cloned() {
                    self.rsvp_modal.open_for(&ev, ev.self_rsvp);
                }
            }
            KeyCode::Char('N') => {
                if let Some(id) = self.selected_event_id.clone() {
                    self.notifications
                        .trigger_manual(id.clone(), Instant::now());
                    TerminalBadgeController::ring_bell();
                    self.alert_modal.open_for(id);
                } else {
                    self.toast = Some(Toast::info("No event selected to alert"));
                }
            }
            KeyCode::Char('s') => {
                let banner_id = self
                    .notifications
                    .active_starting_banner_event(&self.cache.events, now_local(), Instant::now())
                    .map(|(ev, _)| ev.id.clone());
                if let Some(id) = banner_id {
                    self.notifications.snooze_5m(&id, Instant::now());
                    self.toast = Some(Toast::info("Snoozed meeting alert for 5m"));
                }
            }
            KeyCode::Char('x') => {
                let banner_id = self
                    .notifications
                    .active_starting_banner_event(&self.cache.events, now_local(), Instant::now())
                    .map(|(ev, _)| ev.id.clone());
                if let Some(id) = banner_id {
                    self.notifications.dismiss(&id);
                    self.toast = Some(Toast::info("Dismissed meeting alert"));
                }
            }
            // Navigation
            KeyCode::Char('h') | KeyCode::Left => match self.state.view {
                CalendarView::Schedule => self.schedule_move_day(-1),
                _ => self.move_day(-1),
            },
            KeyCode::Char('l') | KeyCode::Right => match self.state.view {
                CalendarView::Schedule => self.schedule_move_day(1),
                _ => self.move_day(1),
            },
            KeyCode::Char('j') | KeyCode::Down => match self.state.view {
                CalendarView::Month | CalendarView::Year => self.move_date_by_weeks(1),
                CalendarView::Schedule => self.schedule_move_event(1),
                _ => self.move_event_selection(1),
            },
            KeyCode::Char('k') | KeyCode::Up => match self.state.view {
                CalendarView::Month | CalendarView::Year => self.move_date_by_weeks(-1),
                CalendarView::Schedule => self.schedule_move_event(-1),
                _ => self.move_event_selection(-1),
            },
            KeyCode::Char('[')
                if matches!(self.state.view, CalendarView::Month | CalendarView::Year) =>
            {
                self.move_event_selection(-1);
            }
            KeyCode::Char(']')
                if matches!(self.state.view, CalendarView::Month | CalendarView::Year) =>
            {
                self.move_event_selection(1);
            }
            KeyCode::Char('{') if self.state.view == CalendarView::Year => {
                self.move_year_month(-1);
            }
            KeyCode::Char('}') if self.state.view == CalendarView::Year => {
                self.move_year_month(1);
            }
            KeyCode::Char('<') => self.move_period(-1),
            KeyCode::Char('>') => self.move_period(1),
            KeyCode::Char('g') | KeyCode::Home => self.handle_go_start(),
            KeyCode::Char('G') | KeyCode::End => self.handle_go_end(),
            KeyCode::Char('u') if ctrl => match self.state.view {
                CalendarView::Schedule => self.schedule_move_event(-10),
                _ => {
                    let step = (self.grid_body_height / 2).max(4);
                    self.scroll_row = self.scroll_row.saturating_sub(step);
                }
            },
            KeyCode::Char('+') | KeyCode::Char('=') => {
                if self.state.view == CalendarView::Schedule {
                    self.state.schedule_cozy = true;
                    self.save_state();
                    self.toast = Some(Toast::info("Schedule: Cozy mode"));
                } else {
                    self.adjust_zoom(true);
                }
            }
            KeyCode::Char('-') => {
                if self.state.view == CalendarView::Schedule {
                    self.state.schedule_cozy = false;
                    self.save_state();
                    self.toast = Some(Toast::info("Schedule: Compact mode"));
                } else {
                    self.adjust_zoom(false);
                }
            }
            KeyCode::Char('t') => {
                let today = now_local().date_naive();
                self.selected_date =
                    if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
                        && !self.state.seven_day_mode
                    {
                        clamp_weekday_for_5day(today)
                    } else {
                        today
                    };
                if self.state.view == CalendarView::Schedule {
                    self.schedule_scroll.set(0);
                    self.snap_schedule_selection_near(self.selected_date);
                } else {
                    self.select_default_event_for_day();
                }
                if self.selected_event_id.is_none() {
                    self.pending_scroll_to_now = true;
                }
                self.scroll_to_now();
                if self.state.view == CalendarView::Year {
                    self.ensure_year_summary_loaded(self.selected_date.year());
                }
                self.ensure_window_loaded();
            }
            KeyCode::Char('W') => {
                self.state.seven_day_mode = !self.state.seven_day_mode;
                if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
                    && !self.state.seven_day_mode
                {
                    self.selected_date = clamp_weekday_for_5day(self.selected_date);
                }
                self.save_state();
                self.ensure_valid_selection();
                self.toast = Some(Toast::info(if self.state.seven_day_mode {
                    "7-day full week"
                } else {
                    "5-day workweek"
                }));
            }
            KeyCode::Char('D') => {
                self.state.show_declined = !self.state.show_declined;
                self.save_state();
                self.ensure_valid_selection();
                self.toast = Some(Toast::info(if self.state.show_declined {
                    "Showing declined events"
                } else {
                    "Hiding declined events"
                }));
            }
            KeyCode::Tab | KeyCode::Char('u') => self.jump_next_pending_rsvp(),
            KeyCode::Enter => match self.state.view {
                CalendarView::Month => self.switch_view(CalendarView::Day),
                CalendarView::Year => self.switch_view(CalendarView::Month),
                _ => {
                    if self.selected_event().is_some() {
                        self.details_popup.open();
                    } else {
                        self.toast = Some(Toast::info("No event selected"));
                    }
                }
            },
            KeyCode::Char('o') => {
                if self.selected_event().is_some() {
                    self.details_popup.open();
                } else {
                    self.toast = Some(Toast::info("No event selected"));
                }
            }
            KeyCode::Char('J') => self.action_join_meet_banner_or_selected(),
            KeyCode::Char('M') => self.action_open_map(),
            KeyCode::Char('O') => self.action_open_link_picker(),
            KeyCode::Char('R') => {
                if self.offline {
                    self.toast = Some(Toast::warning("Offline mode — live sync disabled"));
                } else {
                    self.cache.year_summaries.clear();
                    self.trigger_sync(true);
                    self.trigger_contacts_fetch();
                    if self.state.view == CalendarView::Year {
                        self.ensure_year_summary_loaded(self.selected_date.year());
                    }
                }
            }
            KeyCode::Char('L') => {
                if self.offline {
                    self.toast = Some(Toast::warning("Offline mode — sign-in disabled"));
                } else {
                    self.open_login_wizard();
                    if self.login_modal.step == crate::ui::login::LoginStep::Authorize {
                        self.start_login_task();
                    }
                }
            }
            _ => {}
        }

        None
    }

    fn action_edit_selected(&mut self) {
        let Some(ev) = self.selected_event().cloned() else {
            self.toast = Some(Toast::info("No event selected to edit"));
            return;
        };
        if ev.is_recurring() {
            self.recurring_scope.open_for(RecurringOpKind::Edit, &ev);
        } else {
            let draft = EventFormDraft::from_event(&ev, false);
            self.event_form.open_with_draft(draft);
        }
    }

    fn action_edit_selected_in_editor(&mut self) {
        let mut draft = match self.selected_event() {
            Some(ev) => EventFormDraft::from_event(ev, false),
            None => EventFormDraft::new_for_date(self.selected_date, false),
        };
        match self.edit_draft_in_external_editor(&mut draft) {
            Ok(true) => {
                if let Err(err) = draft.to_local_rfc3339_pair(active_tz()) {
                    self.event_form.open_with_draft(draft);
                    self.event_form.error = Some(format!("{err}"));
                } else {
                    self.dispatch_save_draft(draft);
                }
            }
            Ok(false) => {
                self.toast = Some(Toast::info("No changes made in $EDITOR"));
            }
            Err(err) => {
                self.toast = Some(Toast::error(format!("Editor failed: {err:#}")));
            }
        }
    }

    fn action_delete_selected(&mut self) {
        let Some(ev) = self.selected_event().cloned() else {
            self.toast = Some(Toast::info("No event selected to delete"));
            return;
        };
        if ev.is_recurring() {
            self.recurring_scope.open_for(RecurringOpKind::Delete, &ev);
        } else {
            self.delete_confirm.open_for(&ev, false);
        }
    }

    fn switch_view(&mut self, new_view: CalendarView) {
        self.state.view = new_view;
        if matches!(new_view, CalendarView::Week | CalendarView::Month)
            && !self.state.seven_day_mode
        {
            self.selected_date = clamp_weekday_for_5day(self.selected_date);
        }
        self.save_state();
        match new_view {
            CalendarView::Year => {
                self.ensure_valid_selection();
                self.ensure_year_summary_loaded(self.selected_date.year());
            }
            CalendarView::Schedule => {
                self.schedule_scroll.set(0);
                self.snap_schedule_selection_near(self.selected_date);
                self.ensure_window_loaded();
            }
            _ => {
                self.ensure_valid_selection();
                if new_view.is_time_grid() {
                    self.scroll_to_selected_event();
                }
                self.ensure_window_loaded();
            }
        }
    }

    fn move_day(&mut self, delta: i64) {
        let mut next = self.selected_date + Duration::days(delta);
        if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
            && !self.state.seven_day_mode
        {
            while matches!(next.weekday(), Weekday::Sat | Weekday::Sun) {
                next += Duration::days(if delta >= 0 { 1 } else { -1 });
            }
        }
        let prev_year = self.selected_date.year();
        self.selected_date = next;
        self.select_default_event_for_day();
        self.scroll_to_selected_event();
        if self.state.view == CalendarView::Year && next.year() != prev_year {
            self.ensure_year_summary_loaded(next.year());
        }
        self.ensure_window_loaded();
    }

    fn move_date_by_weeks(&mut self, delta_weeks: i64) {
        let prev_year = self.selected_date.year();
        let mut next = self.selected_date + Duration::days(delta_weeks * 7);
        if self.state.view == CalendarView::Month && !self.state.seven_day_mode {
            next = clamp_weekday_for_5day(next);
        }
        self.selected_date = next;
        self.select_default_event_for_day();
        if self.state.view == CalendarView::Year && next.year() != prev_year {
            self.ensure_year_summary_loaded(next.year());
        }
        self.ensure_window_loaded();
    }

    fn move_year_month(&mut self, delta_months: i32) {
        let prev_year = self.selected_date.year();
        self.selected_date = shift_month(self.selected_date, delta_months);
        self.select_default_event_for_day();
        if self.selected_date.year() != prev_year {
            self.ensure_year_summary_loaded(self.selected_date.year());
        }
        self.ensure_window_loaded();
    }

    fn move_period(&mut self, dir: i32) {
        let d = i64::from(dir);
        let prev_year = self.selected_date.year();
        self.selected_date = match self.state.view {
            CalendarView::Day => self.selected_date + Duration::days(d),
            CalendarView::FourDay => self.selected_date + Duration::days(d * 4),
            CalendarView::Week => self.selected_date + Duration::days(d * 7),
            CalendarView::Month | CalendarView::Schedule => shift_month(self.selected_date, dir),
            CalendarView::Year => shift_month(self.selected_date, dir * 12),
        };
        if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
            && !self.state.seven_day_mode
        {
            self.selected_date = clamp_weekday_for_5day(self.selected_date);
        }
        if self.state.view == CalendarView::Schedule {
            self.schedule_scroll.set(0);
            self.snap_schedule_selection_near(self.selected_date);
        } else {
            self.select_default_event_for_day();
            self.scroll_to_selected_event();
        }
        if self.state.view == CalendarView::Year && self.selected_date.year() != prev_year {
            self.ensure_year_summary_loaded(self.selected_date.year());
        }
        self.ensure_window_loaded();
    }

    fn handle_go_start(&mut self) {
        match self.state.view {
            CalendarView::Month => {
                let mut d =
                    first_day_of_month(self.selected_date.year(), self.selected_date.month());
                if !self.state.seven_day_mode {
                    while matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
                        d += Duration::days(1);
                    }
                }
                self.selected_date = d;
                self.select_default_event_for_day();
                self.ensure_window_loaded();
            }
            CalendarView::Year => {
                self.selected_date =
                    NaiveDate::from_ymd_opt(self.selected_date.year(), 1, 1).unwrap();
                self.select_default_event_for_day();
                self.ensure_window_loaded();
            }
            CalendarView::Schedule => {
                if let Some((d, id)) = self.schedule_flat_events().into_iter().next() {
                    self.selected_date = d;
                    self.selected_event_id = Some(id);
                    self.schedule_scroll.set(0);
                }
            }
            _ => {
                self.scroll_row = 0;
            }
        }
    }

    fn handle_go_end(&mut self) {
        match self.state.view {
            CalendarView::Month => {
                let mut d =
                    last_day_of_month(self.selected_date.year(), self.selected_date.month());
                if !self.state.seven_day_mode {
                    d = clamp_weekday_for_5day(d);
                }
                self.selected_date = d;
                self.select_default_event_for_day();
                self.ensure_window_loaded();
            }
            CalendarView::Year => {
                self.selected_date =
                    NaiveDate::from_ymd_opt(self.selected_date.year(), 12, 31).unwrap();
                self.select_default_event_for_day();
                self.ensure_window_loaded();
            }
            CalendarView::Schedule => {
                if let Some((d, id)) = self.schedule_flat_events().into_iter().last() {
                    self.selected_date = d;
                    self.selected_event_id = Some(id);
                }
            }
            _ => {
                let total = 24u16.saturating_mul(self.state.rows_per_hour);
                self.scroll_row = total.saturating_sub(self.grid_body_height.max(1));
            }
        }
    }

    fn schedule_move_event(&mut self, delta: isize) {
        let flat = self.schedule_flat_events();
        if flat.is_empty() {
            let shift = if delta >= 0 { 30 } else { -14 };
            self.selected_date += Duration::days(shift);
            self.trigger_sync(false);
            return;
        }
        let cur_idx = self
            .selected_event_id
            .as_deref()
            .and_then(|id| {
                flat.iter()
                    .position(|(d, eid)| *d == self.selected_date && eid == id)
            })
            .or_else(|| flat.iter().position(|(d, _)| *d >= self.selected_date))
            .unwrap_or(0);

        if delta > 0 && cur_idx + 1 >= flat.len() {
            self.selected_date += Duration::days(30);
            self.trigger_sync(false);
            return;
        }
        if delta < 0 && cur_idx == 0 {
            self.selected_date -= Duration::days(14);
            self.trigger_sync(false);
            return;
        }

        let target_idx = (cur_idx as isize + delta).clamp(0, (flat.len() - 1) as isize) as usize;
        let (d, id) = &flat[target_idx];
        self.selected_date = *d;
        self.selected_event_id = Some(id.clone());
        self.ensure_window_loaded();
    }

    fn schedule_move_day(&mut self, dir: isize) {
        let flat = self.schedule_flat_events();
        let mut unique_days: Vec<NaiveDate> = Vec::new();
        for (d, _) in &flat {
            if unique_days.last() != Some(d) {
                unique_days.push(*d);
            }
        }
        if unique_days.is_empty() {
            self.selected_date += Duration::days(if dir >= 0 { 30 } else { -14 });
            self.trigger_sync(false);
            return;
        }

        let target_date = if dir > 0 {
            unique_days
                .iter()
                .copied()
                .find(|&d| d > self.selected_date)
        } else {
            unique_days
                .iter()
                .rev()
                .copied()
                .find(|&d| d < self.selected_date)
        };

        if let Some(d) = target_date {
            self.selected_date = d;
            if let Some((_, id)) = flat.iter().find(|(ed, _)| *ed == d) {
                self.selected_event_id = Some(id.clone());
            }
            self.ensure_window_loaded();
        } else {
            self.selected_date += Duration::days(if dir >= 0 { 30 } else { -14 });
            self.trigger_sync(false);
        }
    }

    fn move_event_selection(&mut self, delta: isize) {
        let day_ids: Vec<String> = self
            .selectable_events_on_date(self.selected_date)
            .into_iter()
            .map(|e| e.id.clone())
            .collect();
        if day_ids.is_empty() {
            if self.state.view.is_time_grid() {
                if delta > 0 {
                    let max_scroll = 24u16
                        .saturating_mul(self.state.rows_per_hour)
                        .saturating_sub(self.grid_body_height.max(1));
                    self.scroll_row = self.scroll_row.saturating_add(1).min(max_scroll);
                } else {
                    self.scroll_row = self.scroll_row.saturating_sub(1);
                }
            }
            return;
        }
        let cur_idx = self
            .selected_event_id
            .as_deref()
            .and_then(|id| day_ids.iter().position(|x| x == id));
        let next_idx = match cur_idx {
            Some(i) => {
                let len = day_ids.len() as isize;
                ((i as isize + delta).rem_euclid(len)) as usize
            }
            None => 0,
        };
        self.selected_event_id = Some(day_ids[next_idx].clone());
        self.scroll_to_selected_event();
    }

    fn adjust_zoom(&mut self, zoom_in: bool) {
        let old_rph = self.state.rows_per_hour;
        let new_rph = match (old_rph, zoom_in) {
            (2, true) => 4,
            (4, true) => 6,
            (6, false) => 4,
            (4, false) => 2,
            _ => old_rph,
        };
        if new_rph == old_rph {
            return;
        }
        let top_min = (u32::from(self.scroll_row) * 60) / u32::from(old_rph);
        self.state.rows_per_hour = new_rph;
        let max_scroll = 24u16
            .saturating_mul(new_rph)
            .saturating_sub(self.grid_body_height.max(1));
        self.scroll_row = (((top_min * u32::from(new_rph)) / 60) as u16).min(max_scroll);
        self.save_state();
        let label = match new_rph {
            2 => "Zoom: Compact (2 rows/hr)",
            6 => "Zoom: Expanded (6 rows/hr)",
            _ => "Zoom: Normal (4 rows/hr)",
        };
        self.toast = Some(Toast::info(label));
    }

    fn jump_next_pending_rsvp(&mut self) {
        let mut pending: Vec<(NaiveDate, u32, String)> = self
            .cache
            .events
            .iter()
            .filter(|ev| ev.needs_rsvp())
            .filter_map(|ev| {
                let date = ev
                    .start_local()
                    .map(|dt| dt.date_naive())
                    .or(ev.start_date)?;
                Some((date, ev.start_minutes(date), ev.id.clone()))
            })
            .collect();
        if pending.is_empty() {
            self.toast = Some(Toast::info("No events awaiting RSVP"));
            return;
        }
        pending.sort();
        let next_idx = self
            .selected_event_id
            .as_deref()
            .and_then(|cur| pending.iter().position(|(_, _, id)| id == cur))
            .map(|i| (i + 1) % pending.len())
            .unwrap_or(0);
        let (date, _, id) = &pending[next_idx];
        self.selected_date = *date;
        if matches!(self.state.view, CalendarView::Week | CalendarView::Month)
            && !self.state.seven_day_mode
            && matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
        {
            self.state.seven_day_mode = true;
        }
        self.selected_event_id = Some(id.clone());
        self.scroll_to_selected_event();
        self.ensure_window_loaded();
    }

    fn action_join_meet_banner_or_selected(&mut self) {
        let banner_url = self
            .notifications
            .active_starting_banner_event(&self.cache.events, now_local(), Instant::now())
            .and_then(|(ev, _)| ev.hangout_link.clone().or_else(|| ev.html_link.clone()));
        if let Some(url) = banner_url {
            self.open_external_url(&url);
            return;
        }
        self.action_join_meet_selected();
    }

    fn action_join_meet_selected(&mut self) {
        if let Some(url) = self
            .selected_event()
            .and_then(|e| e.hangout_link.clone().or_else(|| e.html_link.clone()))
        {
            self.open_external_url(&url);
        } else {
            self.toast = Some(Toast::info(
                "Selected event has no video meeting or web link",
            ));
        }
    }

    fn action_open_map(&mut self) {
        if let Some((_, url)) = self
            .selected_event()
            .and_then(|e| e.primary_location_maps_link())
        {
            self.open_external_url(&url);
        } else {
            self.toast = Some(Toast::info("Selected event has no physical location"));
        }
    }

    fn action_open_link_picker(&mut self) {
        let target_ev = self.selected_event().cloned().or_else(|| {
            self.notifications
                .active_starting_banner_event(&self.cache.events, now_local(), Instant::now())
                .map(|(ev, _)| ev.clone())
        });
        let Some(ev) = target_ev else {
            self.toast = Some(Toast::info("No event selected"));
            return;
        };
        self.open_link_picker_for_event(&ev);
    }

    fn open_link_picker_for_event(&mut self, ev: &CalendarEvent) {
        let links = collect_event_links(ev);
        if links.is_empty() {
            self.toast = Some(Toast::info("Selected event has no links"));
            return;
        }
        self.link_picker.open_with_links(links);
    }

    fn dispatch_cross_dash_url(&mut self, url: &str, new_tab: bool, force_browser: bool) {
        if force_browser {
            self.open_external_url(url);
            return;
        }
        match classify_cross_dash_url(url) {
            CrossDashTarget::GdocsDash(target_url) => {
                self.launch_sibling_dash("gdocs-dash", &target_url, new_tab);
            }
            CrossDashTarget::DriveDash(target_url) => {
                self.launch_sibling_dash("drive-dash", &target_url, new_tab);
            }
            CrossDashTarget::Browser(target_url) => {
                self.open_external_url(&target_url);
            }
        }
    }

    fn launch_sibling_dash(&mut self, bin_name: &str, url: &str, new_tab: bool) {
        let Some(bin_path) = resolve_sibling_binary(bin_name) else {
            self.open_external_url(url);
            return;
        };

        let mut args: Vec<String> = Vec::new();
        if let Some(ref acct) = self.paths.account {
            args.push("--account".to_string());
            args.push(acct.clone());
        }
        args.push("--open".to_string());
        args.push(url.to_string());

        if new_tab && is_kmux_managed() {
            let status = std::process::Command::new("kmux")
                .args(["new-tab", "--location", "after", "--title", bin_name, "--"])
                .arg(&bin_path)
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if status.is_ok_and(|s| s.success()) {
                self.toast = Some(Toast::success(format!("Opened in new {bin_name} tab")));
                return;
            }
        }

        let _ = restore_terminal();
        let status_res = std::process::Command::new(&bin_path).args(&args).status();
        let _ = enter_terminal();
        {
            let mut stdout = io::stdout();
            let _ = set_window_title(&mut stdout, "cal-dash");
            if is_kmux_managed() {
                let _ = set_pin_icon(&mut stdout, icons::CALENDAR);
            }
        }
        self.needs_terminal_clear = true;

        match status_res {
            Ok(st) if st.success() => {
                self.toast = Some(Toast::info(format!("Returned from {bin_name}")));
            }
            Ok(st) => {
                self.toast = Some(Toast::warning(format!("{bin_name} exited with {st}")));
            }
            Err(_) => {
                self.open_external_url(url);
            }
        }
    }

    fn spawn_nl_plan(&mut self, request_id: u64, prompt_text: String) {
        let events_snapshot = self.cache.events.clone();
        let contacts = self.ranked_contacts();
        let selected_date = self.selected_date;
        let selected_event_id = self.selected_event_id.clone();
        let user_email = self.cache.user_email.clone();
        let cfg = self.config.nl_command.clone();
        let tx = self.bg_tx.clone();

        tokio::spawn(async move {
            let full_prompt = build_nl_prompt(
                &prompt_text,
                &events_snapshot,
                selected_date,
                selected_event_id.as_deref(),
                &contacts,
                user_email.as_deref(),
            );
            let res = invoke_agy_nl_planner(&cfg, &full_prompt)
                .await
                .map(|plan| {
                    resolve_nl_plan(plan, &events_snapshot, selected_date, user_email.as_deref())
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::NlPlanReady {
                request_id,
                result: res,
            });
        });
    }

    fn spawn_nl_execution(&mut self, actions: Vec<ResolvedNlAction>, notify_guests: bool) {
        if self.offline {
            self.toast = Some(Toast::warning("Offline mode — cannot apply actions"));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast = Some(Toast::warning("Not signed in — press L to sign in"));
            return;
        };

        let cached_events = self.cache.events.clone();
        let user_email = self.cache.user_email.clone();
        let send_updates = if notify_guests { "all" } else { "none" }.to_string();
        let count = actions.len();
        let tx = self.bg_tx.clone();
        self.toast = Some(Toast::info(format!("Applying {count} planned action(s)…")));

        tokio::spawn(async move {
            let mut applied = 0usize;
            let mut errors: Vec<String> = Vec::new();

            for action in actions {
                match action {
                    ResolvedNlAction::Add { draft } | ResolvedNlAction::Modify { draft } => {
                        let su = if draft.attendees_str.trim().is_empty() {
                            "none"
                        } else {
                            send_updates.as_str()
                        };
                        match client
                            .save_event_draft(&draft, user_email.as_deref(), su)
                            .await
                        {
                            Ok(_) => applied += 1,
                            Err(e) => errors.push(format!("{e:#}")),
                        }
                    }
                    ResolvedNlAction::Delete {
                        event_id,
                        delete_series,
                        ..
                    } => {
                        let target_id = if delete_series {
                            cached_events
                                .iter()
                                .find(|e| e.id == event_id)
                                .and_then(|e| e.recurring_event_id.clone())
                                .unwrap_or(event_id)
                        } else {
                            event_id
                        };
                        match client.delete_event(&target_id, &send_updates).await {
                            Ok(()) => applied += 1,
                            Err(e) => errors.push(format!("{e:#}")),
                        }
                    }
                    ResolvedNlAction::Rsvp {
                        event_id,
                        status,
                        scope,
                        note,
                        ..
                    } => {
                        if let Some(ev) = cached_events.iter().find(|e| e.id == event_id) {
                            let base = ev.recurring_series_base_id();
                            let masters: Vec<String> = cached_events
                                .iter()
                                .filter(|e| e.recurring_series_base_id() == base)
                                .filter_map(|e| e.recurring_event_id.clone())
                                .collect();
                            match client
                                .rsvp_event(
                                    ev,
                                    status,
                                    scope,
                                    note.as_deref(),
                                    &masters,
                                    user_email.as_deref().unwrap_or(""),
                                )
                                .await
                            {
                                Ok(()) => applied += 1,
                                Err(e) => errors.push(format!("{e:#}")),
                            }
                        } else {
                            errors.push(format!("RSVP event `{event_id}` not found"));
                        }
                    }
                    ResolvedNlAction::WorkLocation { date, location } => {
                        match client.set_working_location(date, &location).await {
                            Ok(_) => applied += 1,
                            Err(e) => errors.push(format!("{e:#}")),
                        }
                    }
                }
            }

            let _ = tx.send(BgEvent::NlExecutionDone { applied, errors });
        });
    }
}

/// Parse CLI `--date YYYY-MM-DD`.
pub fn parse_cli_date(raw: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| anyhow::anyhow!("invalid --date `{raw}` (expected YYYY-MM-DD)"))
}

pub fn filter_events<'a>(
    events: &'a [CalendarEvent],
    show_declined: bool,
    search_query: &str,
) -> Vec<&'a CalendarEvent> {
    let q = search_query.trim().to_lowercase();
    events
        .iter()
        .filter(|ev| {
            if !show_declined && ev.self_rsvp == RsvpStatus::Declined {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            if ev.event_type == "workingLocation" {
                return true;
            }
            ev.summary.to_lowercase().contains(&q)
                || ev
                    .description
                    .as_deref()
                    .is_some_and(|d| d.to_lowercase().contains(&q))
                || ev
                    .location
                    .as_deref()
                    .is_some_and(|l| l.to_lowercase().contains(&q))
                || ev.attendees.iter().any(|a| {
                    a.email.to_lowercase().contains(&q)
                        || a.display_name
                            .as_deref()
                            .is_some_and(|n| n.to_lowercase().contains(&q))
                })
        })
        .collect()
}

pub fn selectable_events_from<'a>(
    filtered: &[&'a CalendarEvent],
    date: NaiveDate,
) -> Vec<&'a CalendarEvent> {
    let mut items: Vec<&CalendarEvent> = filtered
        .iter()
        .copied()
        .filter(|ev| ev.event_type != "workingLocation" && ev.occurs_on_date(date))
        .collect();
    items.sort_by(|a, b| {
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
    items
}

pub fn compute_year_day_summary(
    date: NaiveDate,
    visible_events: &[&CalendarEvent],
    year_summaries: &HashMap<i32, HashMap<String, YearDaySummary>>,
    synced_window: Option<(NaiveDate, NaiveDate)>,
    search_non_empty: bool,
    show_declined: bool,
) -> YearDaySummary {
    let in_synced = synced_window.is_some_and(|(lo, hi)| date >= lo && date <= hi);
    if search_non_empty || in_synced {
        let mut summary = YearDaySummary::default();
        for &ev in visible_events {
            if ev.event_type == "workingLocation" || !ev.occurs_on_date(date) {
                continue;
            }
            if ev.self_rsvp == RsvpStatus::Declined {
                summary.declined_count += 1;
                let _ = show_declined;
            } else {
                summary.event_count += 1;
                if ev.event_type == "outOfOffice" {
                    summary.has_ooo = true;
                }
                if ev.is_all_day_banner() {
                    summary.has_all_day = true;
                }
            }
        }
        return summary;
    }

    let key = date.format("%Y-%m-%d").to_string();
    year_summaries
        .get(&date.year())
        .and_then(|m| m.get(&key))
        .cloned()
        .unwrap_or_default()
}

pub fn build_schedule_days<'a>(
    filtered_events: &[&'a CalendarEvent],
    all_events: &'a [CalendarEvent],
    loaded_window: Option<(NaiveDate, NaiveDate)>,
    synced_window: Option<(NaiveDate, NaiveDate)>,
    anchor: NaiveDate,
) -> Vec<ScheduleDayGroup<'a>> {
    let (win_start, win_end) = match (loaded_window, synced_window) {
        (Some((l0, l1)), Some((s0, s1))) => (l0.min(s0), l1.max(s1)),
        (Some(w), None) | (None, Some(w)) => w,
        (None, None) => (anchor - Duration::days(14), anchor + Duration::days(90)),
    };

    let today = now_local().date_naive();
    let mut groups = Vec::new();
    let mut d = win_start;
    while d <= win_end {
        let events = selectable_events_from(filtered_events, d);
        let is_today = d == today;
        if !events.is_empty() || is_today {
            let work_location = all_events
                .iter()
                .find(|ev| ev.event_type == "workingLocation" && ev.occurs_on_date(d))
                .and_then(|ev| ev.work_location.as_ref());
            groups.push(ScheduleDayGroup {
                date: d,
                is_today,
                work_location,
                events,
            });
        }
        d += Duration::days(1);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ev(id: &str, start: &str, end: &str) -> CalendarEvent {
        CalendarEvent {
            id: id.to_string(),
            ical_uid: None,
            summary: id.to_string(),
            description: None,
            location: None,
            start_rfc3339: Some(start.to_string()),
            end_rfc3339: Some(end.to_string()),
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
    fn year_day_summary_overlays_live_window_and_falls_back_to_year_cache() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let d_in = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let d_out = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();

        let ev = make_ev(
            "live1",
            "2026-07-15T10:00:00-07:00",
            "2026-07-15T11:00:00-07:00",
        );
        let visible = vec![&ev];
        let mut year_map: HashMap<i32, HashMap<String, YearDaySummary>> = HashMap::new();
        let mut y2026 = HashMap::new();
        y2026.insert(
            "2026-07-15".to_string(),
            YearDaySummary {
                event_count: 9,
                ..Default::default()
            },
        );
        y2026.insert(
            "2026-11-20".to_string(),
            YearDaySummary {
                event_count: 4,
                has_ooo: true,
                ..Default::default()
            },
        );
        year_map.insert(2026, y2026);

        let win = Some((
            NaiveDate::from_ymd_opt(2026, 7, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 7, 31).unwrap(),
        ));

        let s_in = compute_year_day_summary(d_in, &visible, &year_map, win, false, true);
        assert_eq!(s_in.event_count, 1);

        let s_out = compute_year_day_summary(d_out, &visible, &year_map, win, false, true);
        assert_eq!(s_out.event_count, 4);
        assert!(s_out.has_ooo);
    }

    #[test]
    fn build_schedule_days_hides_empty_days_but_inserts_empty_today_divider() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let today = now_local().date_naive();
        let d_before = today - Duration::days(2);
        let d_after = today + Duration::days(3);

        let tz = active_tz();
        let ev1 = make_ev(
            "before",
            &crate::models::local_datetime_to_rfc3339(
                d_before,
                chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                tz,
            ),
            &crate::models::local_datetime_to_rfc3339(
                d_before,
                chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
                tz,
            ),
        );
        let ev2 = make_ev(
            "after",
            &crate::models::local_datetime_to_rfc3339(
                d_after,
                chrono::NaiveTime::from_hms_opt(14, 0, 0).unwrap(),
                tz,
            ),
            &crate::models::local_datetime_to_rfc3339(
                d_after,
                chrono::NaiveTime::from_hms_opt(15, 0, 0).unwrap(),
                tz,
            ),
        );
        let all = vec![ev1, ev2];
        let filtered: Vec<&CalendarEvent> = all.iter().collect();
        let win = Some((d_before - Duration::days(1), d_after + Duration::days(1)));

        let groups = build_schedule_days(&filtered, &all, win, win, today);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].date, d_before);
        assert_eq!(groups[1].date, today);
        assert!(groups[1].is_today);
        assert!(groups[1].events.is_empty());
        assert_eq!(groups[2].date, d_after);
    }

    #[test]
    fn primary_timezone_swap_with_secondary_and_clear() {
        let _tz_lock = crate::models::tz_test_guard();
        let tmp = std::env::temp_dir().join(format!("cal-dash-tz-swap-{}", std::process::id()));
        let paths =
            AppPaths::from_roots(tmp.join("cfg"), tmp.join("data"), tmp.join("cache"), None);
        let mut app = App::new(
            Config::default(),
            paths.config_file.clone(),
            paths,
            None,
            None,
            true,
            0,
        )
        .unwrap();

        set_active_tz(chrono_tz::America::Los_Angeles);
        set_secondary_tz(Some(chrono_tz::Asia::Hong_Kong));

        app.apply_timezone_change(TimezoneTarget::Primary, Some(chrono_tz::Asia::Hong_Kong));
        assert_eq!(active_tz(), chrono_tz::Asia::Hong_Kong);
        assert_eq!(secondary_tz(), Some(chrono_tz::America::Los_Angeles));

        app.apply_timezone_change(TimezoneTarget::Secondary, None);
        assert_eq!(secondary_tz(), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dynamic_periodic_sync_interval_backs_off_when_idle_or_unfocused() {
        // Disabled polling stays 0
        assert_eq!(effective_periodic_sync_interval_secs(0, true, 0), 0);
        // Focused & recently active (< 300s): uses configured poll interval (600s)
        assert_eq!(effective_periodic_sync_interval_secs(600, true, 42), 600);
        assert_eq!(effective_periodic_sync_interval_secs(600, true, 299), 600);
        // Focused but idle >= 300s: backs off to 7200s (2h)
        assert_eq!(effective_periodic_sync_interval_secs(600, true, 300), 7200);
        // Unfocused (even with 0s idle): backs off to 7200s (2h)
        assert_eq!(effective_periodic_sync_interval_secs(600, false, 0), 7200);
        // Focus-gain sync guard is 300s (5 min)
        assert_eq!(FOCUS_SYNC_MIN_GAP_SECS, 300);
    }

    #[test]
    fn ensure_move_slot_visible_scrolls_offscreen_slot_into_view_with_padding() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let tmp = std::env::temp_dir().join(format!("cal-dash-move-scroll-{}", std::process::id()));
        let paths =
            AppPaths::from_roots(tmp.join("cfg"), tmp.join("data"), tmp.join("cache"), None);
        let mut app = App::new(
            Config::default(),
            paths.config_file.clone(),
            paths,
            None,
            None,
            true,
            0,
        )
        .unwrap();

        app.state.rows_per_hour = 4;
        app.grid_body_height = 24; // 6 hours visible
        app.scroll_row = 72; // 18:00..24:00 visible

        let ev = make_ev(
            "ev_move",
            "2026-12-22T14:00:00-08:00",
            "2026-12-22T14:30:00-08:00",
        );
        let slot_date = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let slot_start_dt = chrono::DateTime::parse_from_rfc3339("2026-12-30T09:30:00-08:00")
            .unwrap()
            .with_timezone(&Utc);
        let slot_end_dt = chrono::DateTime::parse_from_rfc3339("2026-12-30T10:00:00-08:00")
            .unwrap()
            .with_timezone(&Utc);

        app.move_mode = Some(MoveModeState {
            moving_event: ev,
            return_view: None,
            ignore_guests: false,
            all_grid_hours: false,
            freebusy_by_week: HashMap::new(),
            freebusy_loading_weeks: HashSet::new(),
            slots: vec![CandidateSlot {
                date: slot_date,
                start_mins: 9 * 60 + 30,
                end_mins: 10 * 60,
                start_dt: slot_start_dt,
                end_dt: slot_end_dt,
                score: 0,
                shortcut: Some(1),
            }],
            cursor_slot_idx: Some(0),
        });

        app.ensure_move_slot_visible();
        // Slot top = 9.5 * 4 = row 38; with 1h (4-row) padding -> scroll_row = 34 (08:30)
        assert_eq!(app.scroll_row, 34);
        assert!(38 >= app.scroll_row && 40 <= app.scroll_row + app.grid_body_height);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
