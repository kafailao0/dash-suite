//! Main async application controller, event loop, background calendar sync, and keybindings.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, NaiveDate, Timelike, Utc, Weekday};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dash_auth::{
    expand_tilde, save_client_credentials_from_json, save_client_credentials_from_pair,
    start_login_session, ClientCredentials, TokenManager, SCOPE_CALENDAR,
};
use dash_ui::footer::Toast;
use dash_ui::modals::{
    open_url, ExitAction, ExitModal, HelpModal, OpenUrlStatus, EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, emit_osc8_overlay_with_cursor,
    is_kmux_managed, restore_terminal, set_pin_icon, set_window_title, HyperlinkRegistry,
};
use dash_ui::theme::{self, ThemeMode, ThemeWatcher};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};

use crate::client::{classify_api_error, CalendarClient, FetchedEventsWindow, PrimaryCalendarMeta};
use crate::config::{icons, AppPaths, Config};
use crate::models::{
    active_tz, clamp_weekday_for_5day, compute_conflicting_ids, now_local, parse_tz,
    resolve_and_apply_startup_timezones, secondary_tz, shift_month, start_of_week,
    upcoming_meeting_countdown_minutes, CalendarCacheFile, CalendarEvent, CalendarStateFile,
    CalendarView, RsvpStatus, WorkLocationType,
};
use crate::ui::login::{LoginModal, LoginModalAction};
use crate::ui::modals::{
    build_help_modal, ApiErrorAction, ApiErrorModal, EventDetailsAction, EventDetailsPopup,
    ViewPickerAction, ViewPickerModal,
};
use crate::ui::week_grid::visible_dates_for_grid;
use crate::ui::{render_app, RenderContext};

const IDLE_PIN_TODAY_SECS: u64 = 300;
const FOCUS_SYNC_MIN_GAP_SECS: u64 = 15;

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

#[derive(Debug)]
enum BgEvent {
    EventsLoaded {
        window_start: NaiveDate,
        window_end: NaiveDate,
        data: FetchedEventsWindow,
    },
    EventsFailed(String),
    PrimaryMetaLoaded(PrimaryCalendarMeta),
    StartupEventResolved(Option<Box<CalendarEvent>>),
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
    pub loaded_window: Option<(NaiveDate, NaiveDate)>,
    pub pending_startup_event: Option<String>,

    // Search & alerts
    pub search_active: bool,
    pub search_query: String,
    pub alert_banner: Option<String>,

    // Sync & runtime
    client: Option<CalendarClient>,
    bg_tx: mpsc::UnboundedSender<BgEvent>,
    bg_rx: mpsc::UnboundedReceiver<BgEvent>,
    syncing: bool,
    spinner_tick: usize,
    last_synced_at: Option<DateTime<Utc>>,
    last_sync_started: Option<Instant>,
    last_interaction: Instant,
    focused: bool,
    toast: Option<Toast>,

    // Modals & UI helpers
    details_popup: EventDetailsPopup,
    view_picker: ViewPickerModal,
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

        // Apply timezone priority chain
        resolve_and_apply_startup_timezones(&state, &cache);

        // Apply config defaults when state.json doesn't yet exist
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
            if state.view == CalendarView::Week && !state.seven_day_mode {
                clamp_weekday_for_5day(today)
            } else {
                today
            }
        });

        // If user explicitly asked for a weekend date in 5-day Week mode, enable 7-day mode so it's visible
        if let Some(sd) = startup_date {
            if state.view == CalendarView::Week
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
            loaded_window: None,
            pending_startup_event: startup_event,
            search_active: false,
            search_query: String::new(),
            alert_banner: None,
            client: None,
            bg_tx,
            bg_rx,
            syncing: false,
            spinner_tick: 0,
            last_synced_at,
            last_sync_started: None,
            last_interaction: Instant::now(),
            focused: true,
            toast: None,
            details_popup: EventDetailsPopup::default(),
            view_picker: ViewPickerModal::default(),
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

        // Try focusing --event from cache immediately if present
        if let Some(target) = app.pending_startup_event.clone() {
            if app.focus_cached_event(&target) {
                app.pending_startup_event = None;
            }
        }
        if app.selected_event_id.is_none() {
            app.select_default_event_for_day();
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

            // Drain background events
            while let Ok(ev) = self.bg_rx.try_recv() {
                self.handle_bg_event(ev).await;
            }

            // Expire toasts & tick spinner / periodic sync / idle pin-to-today
            if last_tick.elapsed() >= StdDuration::from_millis(120) {
                last_tick = Instant::now();
                self.spinner_tick = self.spinner_tick.wrapping_add(1);
                if self.login_modal.open {
                    self.login_modal.tick();
                }
                if self.toast.as_ref().is_some_and(Toast::is_expired_now) {
                    self.toast = None;
                }
                self.maybe_idle_pin_to_today();
                self.maybe_periodic_sync();
            }

            // Render frame
            self.draw_frame(terminal)?;

            // Poll crossterm events with short timeout for smooth spinner animation
            if event::poll(StdDuration::from_millis(80))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        self.last_interaction = Instant::now();
                        if let Some(exit) = self.handle_key(key).await {
                            self.save_state();
                            return Ok(exit);
                        }
                    }
                    Event::Paste(text) => {
                        self.last_interaction = Instant::now();
                        if self.login_modal.open {
                            let action = self.login_modal.handle_paste(&text);
                            self.handle_login_action(action).await;
                        } else if self.search_active {
                            self.search_query.push_str(text.trim());
                            self.ensure_valid_selection();
                        }
                    }
                    Event::FocusGained => {
                        self.focused = true;
                        self.maybe_focus_gain_sync();
                    }
                    Event::FocusLost => {
                        self.focused = false;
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
                let client = CalendarClient::new(Arc::new(tm));
                self.client = Some(client);
                self.trigger_sync(true);
                self.trigger_primary_meta();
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
            LoginModalAction::Close => {
                self.cancel_login_task();
            }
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
                    Err(err) => {
                        self.login_modal.error = Some(format!("{err:#}"));
                    }
                }
            }
            LoginModalAction::SaveJsonAndStart(raw_json) => {
                match save_client_credentials_from_json(&self.paths.auth, &raw_json) {
                    Ok(_) => {
                        self.config.client_secret_path = None;
                        self.login_modal.enter_step_authorize();
                        self.start_login_task();
                    }
                    Err(err) => {
                        self.login_modal.error = Some(format!("{err:#}"));
                    }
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
                    Err(err) => {
                        self.login_modal.error = Some(format!("{err:#}"));
                    }
                }
            }
            LoginModalAction::BackToCredentials => {
                self.cancel_login_task();
            }
            LoginModalAction::RestartSession => {
                self.start_login_task();
            }
            LoginModalAction::SubmitRedirect(raw) => {
                if let Some(tx) = self.login_manual_tx.take() {
                    let _ = tx.send(raw);
                } else {
                    self.login_modal.error =
                        Some("OAuth session is not active — press Ctrl-r to restart.".to_string());
                }
            }
            LoginModalAction::CopyAuthUrl(_) => {}
            LoginModalAction::OpenAuthUrl(url) => {
                self.open_external_url(&url);
            }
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
                self.loaded_window = Some((window_start, window_end));
                self.merge_fetched_events(window_start, window_end, data);
                self.last_synced_at = Some(Utc::now());
                self.cache.last_synced_rfc3339 = self.last_synced_at.map(|t| t.to_rfc3339());
                let _ = self.cache.save(&self.paths.cache_file);

                if let Some(target) = self.pending_startup_event.clone() {
                    if self.focus_cached_event(&target) {
                        self.pending_startup_event = None;
                    }
                }
                self.ensure_valid_selection();
            }
            BgEvent::EventsFailed(err) => {
                self.syncing = false;
                if let Some(info) = classify_api_error(&err) {
                    self.api_error_modal.show(info);
                } else {
                    self.toast = Some(Toast::error(err));
                }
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
                if let Some(existing) = self.cache.events.iter_mut().find(|e| e.id == ev.id) {
                    *existing = ev;
                } else {
                    self.cache.events.push(ev);
                }
                self.focus_cached_event(&target_id);
                self.pending_startup_event = None;
                self.ensure_window_loaded();
            }
            BgEvent::StartupEventResolved(None) => {
                if let Some(target) = self.pending_startup_event.take() {
                    self.toast = Some(Toast::warning(format!("Event not found: {target}")));
                }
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

    fn merge_fetched_events(
        &mut self,
        window_start: NaiveDate,
        window_end: NaiveDate,
        data: FetchedEventsWindow,
    ) {
        for (mid, rules) in data.master_recurrence_updates {
            self.cache.master_recurrence.insert(mid, rules);
        }
        if let Some(tz_str) = data.calendar_timezone {
            self.cache.timezone = Some(tz_str);
        }

        // Replace cached events whose dates fall inside [window_start, window_end] with fresh results,
        // preserving cached events outside the window.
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
        (anchor - Duration::days(21), anchor + Duration::days(42))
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
            Some((lo, hi)) => {
                self.selected_date < lo + Duration::days(7)
                    || self.selected_date > hi - Duration::days(7)
            }
        };
        if needs_fetch {
            self.trigger_sync(false);
        }
    }

    fn maybe_periodic_sync(&mut self) {
        if self.offline || self.poll_interval_secs == 0 || self.syncing || self.client.is_none() {
            return;
        }
        let elapsed = self
            .last_sync_started
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(u64::MAX);
        if elapsed >= self.poll_interval_secs {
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
        if self.any_modal_open() || self.search_active {
            return;
        }
        if self.last_interaction.elapsed().as_secs() < IDLE_PIN_TODAY_SECS {
            return;
        }
        let today = now_local().date_naive();
        let target = if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
            clamp_weekday_for_5day(today)
        } else {
            today
        };
        if self.selected_date != target {
            self.selected_date = target;
            self.select_default_event_for_day();
            self.scroll_to_now();
            self.ensure_window_loaded();
        }
        self.last_interaction = Instant::now();
    }

    fn any_modal_open(&self) -> bool {
        self.exit_modal.open
            || self.help_modal.open
            || self.login_modal.open
            || self.api_error_modal.is_open()
            || self.view_picker.open
            || self.details_popup.open
    }

    fn save_state(&mut self) {
        self.state.timezone = Some(active_tz().name().to_string());
        self.state.secondary_timezone = secondary_tz().map(|t| t.name().to_string());
        let _ = self.state.save(&self.paths.state_file);
    }

    /// Filter cached events by `show_declined` and active `search_query`.
    fn filtered_events(&self) -> Vec<&CalendarEvent> {
        let q = self.search_query.trim().to_lowercase();
        self.cache
            .events
            .iter()
            .filter(|ev| {
                if !self.state.show_declined && ev.self_rsvp == RsvpStatus::Declined {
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

    /// Ordered selectable events on `date` (all-day banners first, then timed sorted by start time).
    fn selectable_events_on_date(&self, date: NaiveDate) -> Vec<&CalendarEvent> {
        let mut items: Vec<&CalendarEvent> = self
            .filtered_events()
            .into_iter()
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
                    (a.self_rsvp == RsvpStatus::Declined)
                        .cmp(&(b.self_rsvp == RsvpStatus::Declined))
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        items
    }

    fn selected_event(&self) -> Option<&CalendarEvent> {
        let id = self.selected_event_id.as_deref()?;
        self.cache.events.iter().find(|e| e.id == id)
    }

    fn ensure_valid_selection(&mut self) {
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
        if self.state.view == CalendarView::Week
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
        let now_row = ((u32::from(rph) * now_mins) / 60) as u16;
        let lead = rph.saturating_mul(2);
        let max_scroll = 24u16
            .saturating_mul(rph)
            .saturating_sub(self.grid_body_height.max(1));
        self.scroll_row = now_row.saturating_sub(lead).min(max_scroll);
    }

    fn scroll_to_selected_event(&mut self) {
        let Some(ev) = self.selected_event().cloned() else {
            return;
        };
        if ev.is_all_day_banner() {
            return;
        }
        let rph = self.state.rows_per_hour;
        let start_min = ev.start_minutes(self.selected_date);
        let top_row = ((u32::from(rph) * start_min) / 60) as u16;
        let body_h = self.grid_body_height.max(8);
        let max_scroll = 24u16.saturating_mul(rph).saturating_sub(body_h);
        if top_row < self.scroll_row {
            self.scroll_row = top_row.saturating_sub(rph).min(max_scroll);
        } else if top_row >= self.scroll_row + body_h.saturating_sub(2) {
            self.scroll_row = top_row.saturating_sub(body_h / 3).min(max_scroll);
        }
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

        let next_meeting_text = upcoming_meeting_countdown_minutes(&self.cache.events, now_local())
            .map(|(ev, mins)| {
                if mins <= 0 {
                    format!("{} (now)", ev.summary)
                } else if mins < 60 {
                    format!("{} in {mins}m", ev.summary)
                } else {
                    format!("{} in {}h{}m", ev.summary, mins / 60, mins % 60)
                }
            });

        let ctx = RenderContext {
            view: self.state.view,
            selected_date: self.selected_date,
            seven_day_mode: self.state.seven_day_mode,
            show_declined: self.state.show_declined,
            rows_per_hour: self.state.rows_per_hour,
            scroll_row: self.scroll_row,
            visible_events: &visible_events,
            all_events: &self.cache.events,
            day_events: &day_events,
            selected_event,
            working_hours: &self.cache.working_hours,
            conflicting_by_date: &conflicting_by_date,
            today_work_location: today_work_location.as_ref(),
            alert_banner: self.alert_banner.as_deref(),
            syncing: self.syncing,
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
        };

        let mut render_out = crate::ui::RenderOutput::default();
        let completed = terminal.draw(|frame| {
            let area = frame.area();
            render_out = render_app(
                area,
                frame.buffer_mut(),
                &ctx,
                &mut self.details_popup,
                &self.view_picker,
                &self.api_error_modal,
                &self.login_modal,
                &mut self.help_modal,
                &self.exit_modal,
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

        // 5. ViewPickerModal
        if self.view_picker.open {
            if let ViewPickerAction::Select(new_view) = self.view_picker.handle_key(key) {
                self.switch_view(new_view);
            }
            return None;
        }

        // 6. EventDetailsPopup
        if self.details_popup.open {
            match self.details_popup.handle_key(key) {
                EventDetailsAction::JoinMeet => self.action_join_meet(),
                EventDetailsAction::OpenMap => self.action_open_map(),
                EventDetailsAction::OpenWebLink => self.action_open_web(),
                EventDetailsAction::Close | EventDetailsAction::None => {}
            }
            return None;
        }

        // 7. Search input mode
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

        // 8. Normal mode
        match key.code {
            KeyCode::Char('?') => {
                self.help_modal.toggle();
            }
            KeyCode::Esc => {
                if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.ensure_valid_selection();
                } else {
                    self.exit_modal.open();
                }
            }
            KeyCode::Char('q') => {
                self.exit_modal.open();
            }
            KeyCode::Char('/') => {
                self.search_active = true;
            }
            KeyCode::Char('v') => {
                self.view_picker.open_with_current(self.state.view);
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.move_day(-1);
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.move_day(1);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.move_event_selection(1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.move_event_selection(-1);
            }
            KeyCode::Char('<') => {
                self.move_period(-1);
            }
            KeyCode::Char('>') => {
                self.move_period(1);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.scroll_row = 0;
            }
            KeyCode::Char('G') | KeyCode::End => {
                let total = 24u16.saturating_mul(self.state.rows_per_hour);
                self.scroll_row = total.saturating_sub(self.grid_body_height.max(1));
            }
            KeyCode::Char('d') if ctrl => {
                let step = (self.grid_body_height / 2).max(4);
                let max_scroll = 24u16
                    .saturating_mul(self.state.rows_per_hour)
                    .saturating_sub(self.grid_body_height.max(1));
                self.scroll_row = self.scroll_row.saturating_add(step).min(max_scroll);
            }
            KeyCode::Char('u') if ctrl => {
                let step = (self.grid_body_height / 2).max(4);
                self.scroll_row = self.scroll_row.saturating_sub(step);
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.adjust_zoom(true);
            }
            KeyCode::Char('-') => {
                self.adjust_zoom(false);
            }
            KeyCode::Char('t') => {
                let today = now_local().date_naive();
                self.selected_date =
                    if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
                        clamp_weekday_for_5day(today)
                    } else {
                        today
                    };
                self.select_default_event_for_day();
                self.scroll_to_now();
                self.ensure_window_loaded();
            }
            KeyCode::Char('W') => {
                self.state.seven_day_mode = !self.state.seven_day_mode;
                if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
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
            KeyCode::Tab | KeyCode::Char('u') => {
                self.jump_next_pending_rsvp();
            }
            KeyCode::Enter | KeyCode::Char('o') => {
                if self.selected_event().is_some() {
                    self.details_popup.open();
                } else {
                    self.toast = Some(Toast::info("No event selected"));
                }
            }
            KeyCode::Char('J') => self.action_join_meet(),
            KeyCode::Char('M') => self.action_open_map(),
            KeyCode::Char('O') => self.action_open_web(),
            KeyCode::Char('R') => {
                if self.offline {
                    self.toast = Some(Toast::warning("Offline mode — live sync disabled"));
                } else {
                    self.trigger_sync(true);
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

    fn switch_view(&mut self, new_view: CalendarView) {
        self.state.view = new_view;
        if new_view == CalendarView::Week && !self.state.seven_day_mode {
            self.selected_date = clamp_weekday_for_5day(self.selected_date);
        }
        self.save_state();
        self.ensure_valid_selection();
        if new_view.is_time_grid() {
            self.scroll_to_selected_event();
        }
    }

    fn move_day(&mut self, delta: i64) {
        let mut next = self.selected_date + Duration::days(delta);
        if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
            while matches!(next.weekday(), Weekday::Sat | Weekday::Sun) {
                next += Duration::days(if delta >= 0 { 1 } else { -1 });
            }
        }
        self.selected_date = next;
        self.select_default_event_for_day();
        self.scroll_to_selected_event();
        self.ensure_window_loaded();
    }

    fn move_period(&mut self, dir: i32) {
        let d = i64::from(dir);
        self.selected_date = match self.state.view {
            CalendarView::Day => self.selected_date + Duration::days(d),
            CalendarView::FourDay => self.selected_date + Duration::days(d * 4),
            CalendarView::Week | CalendarView::Schedule => {
                self.selected_date + Duration::days(d * 7)
            }
            CalendarView::Month => shift_month(self.selected_date, dir),
            CalendarView::Year => shift_month(self.selected_date, dir * 12),
        };
        if self.state.view == CalendarView::Week && !self.state.seven_day_mode {
            self.selected_date = clamp_weekday_for_5day(self.selected_date);
        }
        self.select_default_event_for_day();
        self.scroll_to_selected_event();
        self.ensure_window_loaded();
    }

    fn move_event_selection(&mut self, delta: isize) {
        let day_ids: Vec<String> = self
            .selectable_events_on_date(self.selected_date)
            .into_iter()
            .map(|e| e.id.clone())
            .collect();
        if day_ids.is_empty() {
            // If no events on day, scroll the time grid gently instead
            if delta > 0 {
                let max_scroll = 24u16
                    .saturating_mul(self.state.rows_per_hour)
                    .saturating_sub(self.grid_body_height.max(1));
                self.scroll_row = self.scroll_row.saturating_add(1).min(max_scroll);
            } else {
                self.scroll_row = self.scroll_row.saturating_sub(1);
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
        // Preserve the top visible minute of day across zoom changes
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
        if self.state.view == CalendarView::Week
            && !self.state.seven_day_mode
            && matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
        {
            self.state.seven_day_mode = true;
        }
        self.selected_event_id = Some(id.clone());
        self.scroll_to_selected_event();
        self.ensure_window_loaded();
    }

    fn action_join_meet(&mut self) {
        if let Some(url) = self.selected_event().and_then(|e| e.hangout_link.clone()) {
            self.open_external_url(&url);
        } else {
            self.toast = Some(Toast::info("Selected event has no video meeting link"));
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

    fn action_open_web(&mut self) {
        if let Some(url) = self.selected_event().and_then(|e| e.html_link.clone()) {
            self.open_external_url(&url);
        } else {
            self.toast = Some(Toast::info("Selected event has no web link"));
        }
    }
}

/// Parse CLI `--date YYYY-MM-DD`.
pub fn parse_cli_date(raw: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| anyhow::anyhow!("invalid --date `{raw}` (expected YYYY-MM-DD)"))
}

fn filter_events<'a>(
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

fn selectable_events_from<'a>(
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

#[allow(dead_code)]
fn _keep_parse_tz_referenced() {
    let _ = parse_tz;
}
