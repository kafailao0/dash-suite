//! Main async application controller, event loop, background workers, and terminal lifecycle.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use dash_auth::{
    expand_tilde, save_client_credentials_from_json, save_client_credentials_from_pair,
    start_login_session, ClientCredentials, TokenManager,
};
use dash_ui::focus::FocusState;
use dash_ui::footer::{DynamicFooter, FooterModel, KeyHint, Toast};
use dash_ui::modals::{
    open_url, ExitAction, ExitModal, HelpEntry, HelpModal, HelpSection, OpenUrlStatus,
    EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, copy_to_clipboard,
    delete_kitty_images, emit_osc8_overlay_with_cursor, restore_terminal, set_pin_icon,
    set_window_title, HyperlinkRegistry,
};
use dash_ui::theme::{self, ThemeMode, ThemeWatcher};
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};

use crate::api::drive::DriveClient;
use crate::cache::GdocsCache;
use crate::cli::LaunchTarget;
use crate::config::{AppPaths, Config};
use crate::model::{DashboardTab, DriveAbout, DriveComment, DriveFile, FileKind, TypeFilter};
use crate::state::AppState;
use crate::ui::dashboard::{build_triage_rows, render_dashboard, DashboardRow, DashboardView};
use crate::ui::login::{AuthSessionStatus, LoginModal, LoginModalAction, LoginStep};
use crate::ui::modals::{CreateFileModal, CreateModalAction, SnoozeModal, SnoozeModalAction};

/// Material Design document glyph for pinned tabs.
pub const PIN_ICON_GDOCS: &str = "\u{f0219}";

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
    let _ = delete_kitty_images(&mut stdout);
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveView {
    Dashboard,
    /// Temporary placeholder until Milestone 2 wires full `DocPage` and `SheetPage`.
    DocumentPlaceholder {
        file: Box<DriveFile>,
    },
}

enum BgEvent {
    AboutLoaded(Result<DriveAbout, String>),
    ListLoaded {
        cache_key: String,
        files: Vec<DriveFile>,
        next_page_token: Option<String>,
    },
    ListError(String),
    CommentsLoaded {
        file_id: String,
        comments: Vec<DriveComment>,
    },
    FileUpdated(DriveFile),
    FileCreated(DriveFile),
    DirectFileLoaded(Result<DriveFile, String>),
    ChangesDetected {
        new_token: String,
        changed_ids: Vec<String>,
    },
    ApiError(String),
    LoginStarted {
        auth_url: String,
        ssh_tunnel_cmd: String,
        port: u16,
    },
    LoginComplete(Result<(), String>),
}

pub struct App {
    config: Config,
    config_path: PathBuf,
    paths: AppPaths,
    state: AppState,
    cache: GdocsCache,
    drive: Option<DriveClient>,
    offline: bool,
    poll_interval: Duration,

    active_view: ActiveView,
    pending_target: Option<LaunchTarget>,

    // Dashboard state
    rows: Vec<DashboardRow>,
    cursor: usize,
    scroll: usize,
    search_active: bool,
    search_input: ViInput,
    active_search_query: Option<String>,
    hydrated_comment_ids: HashSet<String>,
    pending_g_chord: bool,

    // Modals & chrome
    create_modal: CreateFileModal,
    snooze_modal: SnoozeModal,
    login_modal: LoginModal,
    help_modal: HelpModal,
    exit_modal: ExitModal,
    footer: FooterModel,
    hyperlinks: HyperlinkRegistry,
    theme_watcher: ThemeWatcher,
    focus: FocusState,

    // Async messaging
    bg_tx: mpsc::UnboundedSender<BgEvent>,
    bg_rx: mpsc::UnboundedReceiver<BgEvent>,
    login_cancel_tx: Option<oneshot::Sender<()>>,
    login_manual_tx: Option<oneshot::Sender<String>>,
    in_flight: usize,
    last_poll: Instant,
    last_sync_label: Option<String>,
}

impl App {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        paths: AppPaths,
        launch_target: Option<LaunchTarget>,
        offline: bool,
        poll_interval_secs: u64,
    ) -> Result<Self> {
        let _ = paths.ensure_dirs();
        let state = AppState::load(&paths.state_file);
        let cache = GdocsCache::load(
            paths.metadata_cache_file.clone(),
            paths.docs_cache_dir.clone(),
            paths.sheets_cache_dir.clone(),
            paths.image_cache_dir.clone(),
            config.cache_max_mb,
        );

        let (bg_tx, bg_rx) = mpsc::unbounded_channel();
        let drive = if offline {
            None
        } else {
            Self::try_build_drive_client(&config, &paths).ok()
        };

        let mut app = Self {
            config,
            config_path,
            paths,
            state,
            cache,
            drive,
            offline,
            poll_interval: Duration::from_secs(poll_interval_secs),
            active_view: ActiveView::Dashboard,
            pending_target: launch_target,
            rows: Vec::new(),
            cursor: 0,
            scroll: 0,
            search_active: false,
            search_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Search Google Docs & Sheets..."),
            active_search_query: None,
            hydrated_comment_ids: HashSet::new(),
            pending_g_chord: false,
            create_modal: CreateFileModal::default(),
            snooze_modal: SnoozeModal::default(),
            login_modal: LoginModal::default(),
            help_modal: HelpModal::new(dashboard_help_sections()),
            exit_modal: ExitModal::default(),
            footer: FooterModel::default(),
            hyperlinks: HyperlinkRegistry::new(),
            theme_watcher: ThemeWatcher::new(),
            focus: FocusState::new(),
            bg_tx,
            bg_rx,
            login_cancel_tx: None,
            login_manual_tx: None,
            in_flight: 0,
            last_poll: Instant::now(),
            last_sync_label: None,
        };

        app.rebuild_dashboard_rows();
        Ok(app)
    }

    fn try_build_drive_client(config: &Config, paths: &AppPaths) -> Result<DriveClient> {
        let secret_path = config.resolved_client_secret_path(paths);
        if !secret_path.exists() || !paths.token_file.exists() {
            anyhow::bail!("OAuth credentials or token missing");
        }
        let tm = TokenManager::load(&secret_path, &paths.token_file)?;
        DriveClient::new(tm)
    }

    pub async fn run(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        should_exit: Arc<AtomicBool>,
    ) -> Result<AppExit> {
        let mut stdout = io::stdout();
        let _ = set_window_title(&mut stdout, "gdocs-dash");
        let _ = set_pin_icon(&mut stdout, PIN_ICON_GDOCS);

        if !self.offline && self.drive.is_none() {
            self.open_login_wizard();
        } else {
            self.bootstrap_initial_data();
        }

        let tick_rate = Duration::from_millis(80);
        let mut last_tick = Instant::now();

        loop {
            if should_exit.load(AtomicOrdering::Relaxed) {
                self.persist_on_exit();
                return Ok(AppExit::Quit);
            }

            while let Ok(ev) = self.bg_rx.try_recv() {
                self.handle_bg_event(ev);
            }

            if last_tick.elapsed() >= tick_rate {
                last_tick = Instant::now();
                self.on_tick();
            }

            self.draw(terminal)?;

            let timeout = tick_rate.saturating_sub(last_tick.elapsed());
            if event::poll(timeout)? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if let Some(exit) = self.handle_key(key) {
                            self.persist_on_exit();
                            return Ok(exit);
                        }
                    }
                    Event::Paste(text) => {
                        self.handle_paste(&text);
                    }
                    Event::Mouse(mouse) => {
                        self.handle_mouse(mouse);
                    }
                    Event::FocusGained => {
                        self.focus.on_focus_gained();
                    }
                    Event::FocusLost => {
                        self.focus.on_focus_lost();
                    }
                    _ => {}
                }
            }
        }
    }

    fn persist_on_exit(&self) {
        let _ = self.state.save(&self.paths.state_file);
        let _ = self.cache.save_metadata();
    }

    fn bootstrap_initial_data(&mut self) {
        if let Some(target) = self.pending_target.take() {
            if self.offline {
                if let Some(file) = self.cache.get_file(&target.file_id).cloned() {
                    self.open_file(file);
                } else {
                    self.toast_warning(format!(
                        "File `{}` not found in offline cache",
                        target.file_id
                    ));
                }
            } else if let Some(client) = self.drive.clone() {
                let tx = self.bg_tx.clone();
                let file_id = target.file_id;
                self.in_flight += 1;
                tokio::spawn(async move {
                    let res = client
                        .get_file(&file_id)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(BgEvent::DirectFileLoaded(res));
                });
            }
        }

        if self.offline {
            self.rebuild_dashboard_rows();
            return;
        }

        if let Some(client) = self.drive.clone() {
            let tx = self.bg_tx.clone();
            tokio::spawn(async move {
                let res = client.about().await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(BgEvent::AboutLoaded(res));
            });
        }
        self.refresh_active_list();
    }

    fn on_tick(&mut self) {
        self.theme_watcher.poll();
        self.footer.prune_expired_toast();
        self.footer.syncing = self.in_flight > 0;
        if self.footer.syncing {
            self.footer.tick_spinner();
        }
        if self.login_modal.open {
            self.login_modal.tick();
        }
        if self.state.prune_expired_snoozes(Utc::now()) {
            self.rebuild_dashboard_rows();
        }

        // Background Drive Changes polling when focused
        if !self.offline
            && !self.poll_interval.is_zero()
            && self.focus.is_focused
            && self.drive.is_some()
            && self.last_poll.elapsed() >= self.poll_interval
        {
            self.last_poll = Instant::now();
            self.spawn_changes_poll();
        }
    }

    fn spawn_changes_poll(&mut self) {
        let Some(client) = self.drive.clone() else {
            return;
        };
        let existing_token = self.cache.data.changes_page_token.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let token = match existing_token {
                Some(t) => t,
                None => match client.get_changes_start_token().await {
                    Ok(t) => {
                        let _ = tx.send(BgEvent::ChangesDetected {
                            new_token: t,
                            changed_ids: Vec::new(),
                        });
                        return;
                    }
                    Err(_) => return,
                },
            };
            if let Ok(page) = client.list_changes(&token).await {
                if let Some(new_tok) = page.new_start_page_token.or(page.next_page_token) {
                    let _ = tx.send(BgEvent::ChangesDetected {
                        new_token: new_tok,
                        changed_ids: page.changed_file_ids,
                    });
                }
            }
        });
    }

    fn current_list_cache_key(&self) -> String {
        match &self.active_search_query {
            Some(q) => format!("search:{}", q.trim().to_ascii_lowercase()),
            None => self.state.active_tab.cache_key().to_string(),
        }
    }

    fn refresh_active_list(&mut self) {
        if self.offline {
            self.rebuild_dashboard_rows();
            self.toast_info("Offline mode — showing cached files");
            return;
        }
        let Some(client) = self.drive.clone() else {
            self.open_login_wizard();
            return;
        };
        let tab = self.state.active_tab;
        let search = self.active_search_query.clone();
        let cache_key = self.current_list_cache_key();
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match client
                .list_files(tab, TypeFilter::All, search.as_deref(), None, 60)
                .await
            {
                Ok(page) => {
                    let _ = tx.send(BgEvent::ListLoaded {
                        cache_key,
                        files: page.files,
                        next_page_token: page.next_page_token,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ListError(format!("{err:#}")));
                }
            }
        });
    }

    fn hydrate_top_comments(&mut self) {
        if self.offline {
            return;
        }
        let Some(client) = self.drive.clone() else {
            return;
        };
        let limit = self.config.comment_hydration_limit;
        let to_fetch: Vec<String> = self
            .rows
            .iter()
            .filter_map(|r| r.file().map(|f| f.id.clone()))
            .filter(|id| !self.hydrated_comment_ids.contains(id))
            .take(limit)
            .collect();

        if to_fetch.is_empty() {
            return;
        }
        for id in &to_fetch {
            self.hydrated_comment_ids.insert(id.clone());
        }

        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            // Bounded concurrency (4 at a time) so we stay polite with Drive API quotas.
            let sem = Arc::new(tokio::sync::Semaphore::new(4));
            let mut handles = Vec::new();
            for file_id in to_fetch {
                let client = client.clone();
                let tx = tx.clone();
                let sem = sem.clone();
                handles.push(tokio::spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    if let Ok(comments) = client.list_comments(&file_id).await {
                        let _ = tx.send(BgEvent::CommentsLoaded { file_id, comments });
                    }
                }));
            }
            for h in handles {
                let _ = h.await;
            }
        });
    }

    fn rebuild_dashboard_rows(&mut self) {
        let selected_id = self.selected_file().map(|f| f.id.clone());
        let key = self.current_list_cache_key();
        let files: Vec<DriveFile> = self
            .cache
            .get_list(&key)
            .map(|l| l.files.clone())
            .unwrap_or_default();

        let now = Utc::now();
        let show_groups = self.active_search_query.is_none()
            && self.state.active_tab == DashboardTab::ActionRecent;
        self.rows = build_triage_rows(
            &files,
            self.state.type_filter,
            &|id| self.cache.comment_summary(id),
            &|id| self.state.snooze_until(id, now),
            show_groups,
        );

        // Restore cursor to previously selected file, or first file row.
        if let Some(prev_id) = selected_id {
            if let Some(pos) = self
                .rows
                .iter()
                .position(|r| r.file().map(|f| f.id == prev_id).unwrap_or(false))
            {
                self.cursor = pos;
                return;
            }
        }
        self.cursor = self
            .rows
            .iter()
            .position(|r| r.file().is_some())
            .unwrap_or(0);
    }

    fn selected_file(&self) -> Option<&DriveFile> {
        self.rows.get(self.cursor).and_then(DashboardRow::file)
    }

    fn move_cursor(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let len = self.rows.len() as isize;
        let mut idx = self.cursor as isize;
        for _ in 0..self.rows.len() {
            idx = (idx + delta).clamp(0, len - 1);
            if self.rows[idx as usize].file().is_some() {
                self.cursor = idx as usize;
                return;
            }
            if idx == 0 || idx == len - 1 {
                break;
            }
        }
    }

    fn move_cursor_top(&mut self) {
        if let Some(pos) = self.rows.iter().position(|r| r.file().is_some()) {
            self.cursor = pos;
        }
    }

    fn move_cursor_bottom(&mut self) {
        if let Some(pos) = self.rows.iter().rposition(|r| r.file().is_some()) {
            self.cursor = pos;
        }
    }

    fn open_file(&mut self, file: DriveFile) {
        self.state.record_opened(&file.id);
        let _ = self.state.save(&self.paths.state_file);
        self.active_view = ActiveView::DocumentPlaceholder {
            file: Box::new(file),
        };
    }

    fn handle_bg_event(&mut self, ev: BgEvent) {
        match ev {
            BgEvent::AboutLoaded(Ok(about)) => {
                self.cache.data.about = Some(about);
                let _ = self.cache.save_metadata();
                self.rebuild_dashboard_rows();
            }
            BgEvent::AboutLoaded(Err(err)) => {
                self.toast_warning(format!("Profile fetch: {err}"));
            }
            BgEvent::ListLoaded {
                cache_key,
                files,
                next_page_token,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.cache.set_list(cache_key, files, next_page_token);
                let _ = self.cache.save_metadata();
                self.last_sync_label = Some(format!("synced {}", Utc::now().format("%H:%M")));
                self.rebuild_dashboard_rows();
                self.hydrate_top_comments();
            }
            BgEvent::ListError(err) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_error(err);
            }
            BgEvent::CommentsLoaded { file_id, comments } => {
                self.cache.set_comments(file_id, comments);
                let _ = self.cache.save_metadata();
                self.rebuild_dashboard_rows();
            }
            BgEvent::FileUpdated(file) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.cache.upsert_file(file);
                let _ = self.cache.save_metadata();
                self.rebuild_dashboard_rows();
            }
            BgEvent::FileCreated(file) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let name = file.name.clone();
                self.cache.upsert_file(file.clone());
                self.refresh_active_list();
                self.toast_success(format!("Created \"{name}\""));
                self.open_file(file);
            }
            BgEvent::DirectFileLoaded(Ok(file)) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.cache.upsert_file(file.clone());
                self.open_file(file);
            }
            BgEvent::DirectFileLoaded(Err(err)) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_error(format!("Open failed: {err}"));
            }
            BgEvent::ChangesDetected {
                new_token,
                changed_ids,
            } => {
                self.cache.data.changes_page_token = Some(new_token);
                if !changed_ids.is_empty() {
                    for id in &changed_ids {
                        self.hydrated_comment_ids.remove(id);
                    }
                    self.refresh_active_list();
                }
            }
            BgEvent::ApiError(err) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_error(err);
            }
            BgEvent::LoginStarted {
                auth_url,
                ssh_tunnel_cmd,
                port,
            } => {
                self.login_modal.session = AuthSessionStatus::Waiting {
                    auth_url,
                    ssh_tunnel_cmd,
                    port,
                };
            }
            BgEvent::LoginComplete(Ok(())) => {
                self.login_cancel_tx = None;
                self.login_manual_tx = None;
                self.login_modal.close();
                match Self::try_build_drive_client(&self.config, &self.paths) {
                    Ok(client) => {
                        self.drive = Some(client);
                        self.toast_success("Signed in to Google Workspace");
                        self.bootstrap_initial_data();
                    }
                    Err(err) => {
                        self.toast_error(format!("Client init failed: {err:#}"));
                    }
                }
            }
            BgEvent::LoginComplete(Err(err)) => {
                self.login_cancel_tx = None;
                self.login_manual_tx = None;
                self.login_modal.error = Some(err);
            }
        }
    }

    fn handle_paste(&mut self, pasted: &str) {
        if self.login_modal.open {
            let action = self.login_modal.handle_paste(pasted);
            self.apply_login_action(action);
        } else if self.search_active {
            self.search_input.insert_str(pasted.trim());
        } else if self.create_modal.open {
            self.create_modal.title_input.insert_str(pasted.trim());
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.login_modal.open
            || self.create_modal.open
            || self.snooze_modal.open
            || self.help_modal.open
            || self.exit_modal.open
        {
            return;
        }
        if matches!(self.active_view, ActiveView::Dashboard) {
            match mouse.kind {
                MouseEventKind::ScrollDown => self.move_cursor(1),
                MouseEventKind::ScrollUp => self.move_cursor(-1),
                _ => {}
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<AppExit> {
        // Global Ctrl+C -> Exit modal
        if key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !self.login_modal.open
        {
            if self.exit_modal.open {
                return Some(AppExit::Quit);
            }
            self.exit_modal.open();
            return None;
        }

        if self.exit_modal.open {
            match self.exit_modal.handle_key(key) {
                ExitAction::Quit => return Some(AppExit::Quit),
                ExitAction::Restart => return Some(AppExit::Restart),
                ExitAction::Cancel | ExitAction::None => return None,
            }
        }

        if self.login_modal.open {
            let action = self.login_modal.handle_key(key);
            self.apply_login_action(action);
            return None;
        }

        if self.help_modal.open {
            self.help_modal.handle_key(key);
            return None;
        }

        if self.create_modal.open {
            if let CreateModalAction::Create { title, kind } = self.create_modal.handle_key(key) {
                self.spawn_create_file(title, kind);
            }
            return None;
        }

        if self.snooze_modal.open {
            match self.snooze_modal.handle_key(key) {
                SnoozeModalAction::Snooze(preset) => {
                    if let Some(file) = self.selected_file().cloned() {
                        let wake = preset.wake_time(Utc::now());
                        self.state.snooze(&file.id, wake);
                        let _ = self.state.save(&self.paths.state_file);
                        self.rebuild_dashboard_rows();
                        self.toast_info(format!("Snoozed \"{}\" ({})", file.name, preset.label()));
                    }
                }
                SnoozeModalAction::Unsnooze => {
                    if let Some(file) = self.selected_file().cloned() {
                        self.state.unsnooze(&file.id);
                        let _ = self.state.save(&self.paths.state_file);
                        self.rebuild_dashboard_rows();
                        self.toast_info(format!("Unsnoozed \"{}\"", file.name));
                    }
                }
                SnoozeModalAction::Cancel | SnoozeModalAction::None => {}
            }
            return None;
        }

        // Help toggle
        if !self.search_active && key.code == KeyCode::Char('?') {
            self.help_modal.toggle();
            return None;
        }

        match self.active_view.clone() {
            ActiveView::Dashboard => self.handle_dashboard_key(key),
            ActiveView::DocumentPlaceholder { file } => self.handle_placeholder_key(key, &file),
        }
    }

    fn handle_placeholder_key(&mut self, key: KeyEvent, file: &DriveFile) -> Option<AppExit> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => {
                self.active_view = ActiveView::Dashboard;
            }
            KeyCode::Char('o') => {
                self.open_in_browser(&file.web_url());
            }
            KeyCode::Char('y') => {
                let _ = copy_to_clipboard(&file.web_url());
                self.toast_success("Copied link to clipboard");
            }
            _ => {}
        }
        None
    }

    fn handle_dashboard_key(&mut self, key: KeyEvent) -> Option<AppExit> {
        if self.search_active {
            if key.code == KeyCode::Esc && self.search_input.mode() == ViMode::Normal {
                self.search_active = false;
                return None;
            }
            if key.code == KeyCode::Enter {
                let q = self.search_input.text().trim().to_string();
                self.search_active = false;
                if q.is_empty() {
                    self.active_search_query = None;
                } else {
                    self.active_search_query = Some(q);
                }
                self.rebuild_dashboard_rows();
                self.refresh_active_list();
                return None;
            }
            match self.search_input.handle_key(key) {
                ViAction::Submit => {
                    let q = self.search_input.text().trim().to_string();
                    self.search_active = false;
                    self.active_search_query = if q.is_empty() { None } else { Some(q) };
                    self.rebuild_dashboard_rows();
                    self.refresh_active_list();
                }
                ViAction::Escape => {
                    self.search_active = false;
                }
                _ => {}
            }
            return None;
        }

        if self.pending_g_chord {
            self.pending_g_chord = false;
            if key.code == KeyCode::Char('g') {
                self.move_cursor_top();
                return None;
            }
        }

        match key.code {
            KeyCode::Char('q') => {
                self.exit_modal.open();
            }
            KeyCode::Esc => {
                if self.active_search_query.take().is_some() {
                    self.rebuild_dashboard_rows();
                    self.refresh_active_list();
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_cursor(-1),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_cursor(10);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_cursor(-10);
            }
            KeyCode::Char('g') => {
                self.pending_g_chord = true;
            }
            KeyCode::Char('G') => self.move_cursor_bottom(),
            KeyCode::Char('1') => self.switch_tab(DashboardTab::ActionRecent),
            KeyCode::Char('2') => self.switch_tab(DashboardTab::Owned),
            KeyCode::Char('3') => self.switch_tab(DashboardTab::Shared),
            KeyCode::Char('4') => self.switch_tab(DashboardTab::Starred),
            KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => {
                self.switch_tab(self.state.active_tab.next());
            }
            KeyCode::BackTab | KeyCode::Char('h') | KeyCode::Left => {
                self.switch_tab(self.state.active_tab.prev());
            }
            KeyCode::Char('T') => {
                self.state.type_filter = self.state.type_filter.cycle();
                let _ = self.state.save(&self.paths.state_file);
                self.rebuild_dashboard_rows();
            }
            KeyCode::Char('/') => {
                self.search_active = true;
                self.search_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('r') => {
                self.hydrated_comment_ids.clear();
                self.refresh_active_list();
            }
            KeyCode::Char('s') => {
                self.toggle_selected_star();
            }
            KeyCode::Char('z') => {
                if let Some(file) = self.selected_file().cloned() {
                    let is_snoozed = self.state.is_snoozed(&file.id, Utc::now());
                    self.snooze_modal.open_for(file.name, is_snoozed);
                }
            }
            KeyCode::Char('n') => {
                if self.offline {
                    self.toast_warning("Cannot create files in offline mode");
                } else {
                    self.create_modal.open_with_kind(FileKind::Doc);
                }
            }
            KeyCode::Char('N') => {
                if self.offline {
                    self.toast_warning("Cannot create files in offline mode");
                } else {
                    self.create_modal.open_with_kind(FileKind::Sheet);
                }
            }
            KeyCode::Char('o') => {
                if let Some(file) = self.selected_file().cloned() {
                    self.open_in_browser(&file.web_url());
                }
            }
            KeyCode::Char('y') => {
                if let Some(file) = self.selected_file() {
                    let _ = copy_to_clipboard(&file.web_url());
                    self.toast_success("Copied link to clipboard");
                }
            }
            KeyCode::Char('L') => {
                if !self.offline {
                    self.open_login_wizard();
                }
            }
            KeyCode::Enter => {
                if let Some(file) = self.selected_file().cloned() {
                    self.open_file(file);
                }
            }
            _ => {}
        }
        None
    }

    fn switch_tab(&mut self, tab: DashboardTab) {
        self.active_search_query = None;
        self.state.active_tab = tab;
        let _ = self.state.save(&self.paths.state_file);
        self.rebuild_dashboard_rows();
        self.refresh_active_list();
    }

    fn toggle_selected_star(&mut self) {
        if self.offline {
            self.toast_warning("Cannot update star in offline mode");
            return;
        }
        let Some(file) = self.selected_file().cloned() else {
            return;
        };
        let Some(client) = self.drive.clone() else {
            return;
        };
        let new_starred = !file.starred;
        let mut optimistic = file.clone();
        optimistic.starred = new_starred;
        self.cache.upsert_file(optimistic);
        self.rebuild_dashboard_rows();

        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match client.set_starred(&file.id, new_starred).await {
                Ok(updated) => {
                    let _ = tx.send(BgEvent::FileUpdated(updated));
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Star update failed: {err:#}")));
                }
            }
        });
    }

    fn spawn_create_file(&mut self, title: String, kind: FileKind) {
        let Some(client) = self.drive.clone() else {
            self.toast_warning("Sign in first (`L`) to create files");
            return;
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match client.create_file(&title, kind).await {
                Ok(file) => {
                    let _ = tx.send(BgEvent::FileCreated(file));
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Create failed: {err:#}")));
                }
            }
        });
    }

    fn open_in_browser(&mut self, url: &str) {
        match open_url(url, None) {
            OpenUrlStatus::Opened { .. } => self.toast_info("Opened in browser"),
            OpenUrlStatus::Fallback { .. } => {
                let _ = copy_to_clipboard(url);
                self.toast_info("Copied URL to clipboard");
            }
        }
    }

    fn open_login_wizard(&mut self) {
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let has_secret = secret_path.exists();
        self.login_modal
            .open_for_state(has_secret, secret_path.to_str());
        if has_secret {
            self.start_oauth_session();
        }
    }

    fn start_oauth_session(&mut self) {
        if let Some(cancel) = self.login_cancel_tx.take() {
            let _ = cancel.send(());
        }
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let token_path = self.paths.token_file.clone();
        let port = self.config.oauth_port;
        let scopes = self.config.required_scopes();
        let tx = self.bg_tx.clone();

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (manual_tx, manual_rx) = oneshot::channel();
        self.login_cancel_tx = Some(cancel_tx);
        self.login_manual_tx = Some(manual_tx);

        tokio::spawn(async move {
            match start_login_session("gdocs-dash", &secret_path, &token_path, port, &scopes).await
            {
                Ok(session) => {
                    let _ = tx.send(BgEvent::LoginStarted {
                        auth_url: session.auth_url().to_string(),
                        ssh_tunnel_cmd: session.ssh_tunnel_cmd().to_string(),
                        port: session.port(),
                    });
                    let res = tokio::select! {
                        out = session.wait_and_complete_with_manual(manual_rx) => {
                            out.map(|_| ()).map_err(|e| format!("{e:#}"))
                        }
                        _ = cancel_rx => Err("Login cancelled".to_string()),
                    };
                    let _ = tx.send(BgEvent::LoginComplete(res));
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::LoginComplete(Err(format!("{err:#}"))));
                }
            }
        });
    }

    fn apply_login_action(&mut self, action: LoginModalAction) {
        match action {
            LoginModalAction::None => {}
            LoginModalAction::Close => {
                if let Some(cancel) = self.login_cancel_tx.take() {
                    let _ = cancel.send(());
                }
                self.login_modal.close();
            }
            LoginModalAction::SavePairAndStart {
                client_id,
                client_secret,
            } => match save_client_credentials_from_pair(
                &self.paths.auth,
                &client_id,
                &client_secret,
            ) {
                Ok(_) => {
                    self.config.client_secret_path = None;
                    let _ = self.config.save(&self.config_path);
                    self.login_modal.step = LoginStep::Authorize;
                    self.login_modal.session = AuthSessionStatus::Starting;
                    self.start_oauth_session();
                }
                Err(err) => {
                    self.login_modal.error = Some(format!("{err:#}"));
                }
            },
            LoginModalAction::SaveJsonAndStart(raw_json) => {
                match save_client_credentials_from_json(&self.paths.auth, &raw_json) {
                    Ok(_) => {
                        self.config.client_secret_path = None;
                        let _ = self.config.save(&self.config_path);
                        self.login_modal.step = LoginStep::Authorize;
                        self.login_modal.session = AuthSessionStatus::Starting;
                        self.start_oauth_session();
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
                        self.config.client_secret_path = Some(path);
                        let _ = self.config.save(&self.config_path);
                        self.login_modal.step = LoginStep::Authorize;
                        self.login_modal.session = AuthSessionStatus::Starting;
                        self.start_oauth_session();
                    }
                    Err(err) => {
                        self.login_modal.error = Some(format!("{err:#}"));
                    }
                }
            }
            LoginModalAction::BackToCredentials => {
                if let Some(cancel) = self.login_cancel_tx.take() {
                    let _ = cancel.send(());
                }
            }
            LoginModalAction::RestartSession => {
                self.start_oauth_session();
            }
            LoginModalAction::SubmitRedirect(url) => {
                if let Some(tx) = self.login_manual_tx.take() {
                    let _ = tx.send(url);
                }
            }
            LoginModalAction::CopyAuthUrl(_) => {}
            LoginModalAction::OpenAuthUrl(url) => {
                self.open_in_browser(&url);
            }
        }
    }

    fn draw(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
        self.hyperlinks.clear();
        self.update_footer();

        let theme_mode = self.theme_watcher.mode();
        let mut desired_cursor: Option<(u16, u16)> = None;

        // Keep dashboard scroll aligned with cursor before rendering
        let term_size = terminal.size()?;
        let list_height = term_size.height.saturating_sub(5) as usize;
        if list_height > 0 {
            if self.cursor < self.scroll {
                self.scroll = self.cursor;
            } else if self.cursor >= self.scroll + list_height {
                self.scroll = self.cursor + 1 - list_height;
            }
        }

        let completed = terminal.draw(|frame| {
            let full = frame.area();
            let buf = frame.buffer_mut();

            let layout = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(2)])
                .split(full);

            match &self.active_view {
                ActiveView::Dashboard => {
                    let selected_comments: Vec<DriveComment> = self
                        .selected_file()
                        .and_then(|f| self.cache.get_comments(&f.id))
                        .map(|s| s.to_vec())
                        .unwrap_or_default();

                    let view = DashboardView {
                        active_tab: self.state.active_tab,
                        type_filter: self.state.type_filter,
                        search_active: self.search_active,
                        active_search_query: self.active_search_query.as_deref(),
                        rows: &self.rows,
                        cursor: self.cursor,
                        scroll: self.scroll,
                        selected_comments: &selected_comments,
                        user_email: self
                            .cache
                            .data
                            .about
                            .as_ref()
                            .map(|a| a.user.email_address.as_str())
                            .filter(|s| !s.is_empty()),
                        offline: self.offline,
                        now: Utc::now(),
                    };

                    if let Some(c) = render_dashboard(
                        layout[0],
                        buf,
                        &view,
                        &mut self.search_input,
                        &mut self.hyperlinks,
                    ) {
                        desired_cursor = Some(c);
                    }
                }
                ActiveView::DocumentPlaceholder { file } => {
                    render_placeholder_view(layout[0], buf, file);
                }
            }

            // Footer
            ratatui::widgets::Widget::render(DynamicFooter::new(&self.footer), layout[1], buf);

            // Modals (layered on top)
            if self.create_modal.open {
                desired_cursor = self.create_modal.render(full, buf);
            }
            if self.snooze_modal.open {
                self.snooze_modal.render(full, buf);
            }
            if self.login_modal.open {
                desired_cursor = self.login_modal.render(full, buf, &mut self.hyperlinks);
            }
            if self.help_modal.open {
                self.help_modal.render(full, buf);
            }
            if self.exit_modal.open {
                self.exit_modal.render(full, buf);
            }

            if theme_mode == ThemeMode::Light {
                theme::remap_buffer_to_latte(buf);
            }
        })?;

        // Emit OSC 8 clickable hyperlink overlay + cursor positioning
        let mut stdout = io::stdout();
        let _ = emit_osc8_overlay_with_cursor(
            &mut stdout,
            completed.buffer,
            &self.hyperlinks,
            desired_cursor,
        );
        let _ = stdout.flush();

        Ok(())
    }

    fn update_footer(&mut self) {
        let file_count = self.rows.iter().filter(|r| r.file().is_some()).count();
        self.footer.summary = match &self.active_view {
            ActiveView::Dashboard => {
                let tab = match &self.active_search_query {
                    Some(q) => format!("Search \"{q}\""),
                    None => self.state.active_tab.label().to_string(),
                };
                format!(
                    "{tab} · {file_count} files [{}]",
                    self.state.type_filter.label()
                )
            }
            ActiveView::DocumentPlaceholder { file } => {
                format!("{} · {}", file.kind.label(), file.name)
            }
        };
        self.footer.right_text = self.last_sync_label.clone();
        self.footer.hints = match &self.active_view {
            ActiveView::Dashboard => vec![
                KeyHint::enabled("Enter", "Open"),
                KeyHint::enabled("1-4/Tab", "Tabs"),
                KeyHint::enabled("T", "Type"),
                KeyHint::enabled("/", "Search"),
                KeyHint::enabled("n/N", "New Doc/Sheet"),
                KeyHint::enabled("s", "Star"),
                KeyHint::enabled("z", "Snooze"),
                KeyHint::enabled("r", "Refresh"),
                KeyHint::enabled("q", "Quit"),
            ],
            ActiveView::DocumentPlaceholder { .. } => vec![
                KeyHint::enabled("Esc/q", "Back to Dashboard"),
                KeyHint::enabled("o", "Open in Browser"),
                KeyHint::enabled("y", "Copy Link"),
            ],
        };
    }

    fn toast_info(&mut self, msg: impl Into<String>) {
        self.footer.toast = Some(Toast::info(msg));
    }

    fn toast_success(&mut self, msg: impl Into<String>) {
        self.footer.toast = Some(Toast::success(msg));
    }

    fn toast_warning(&mut self, msg: impl Into<String>) {
        self.footer.toast = Some(Toast::warning(msg));
    }

    fn toast_error(&mut self, msg: impl Into<String>) {
        self.footer.toast = Some(Toast::error(msg));
    }
}

fn render_placeholder_view(area: Rect, buf: &mut Buffer, file: &DriveFile) {
    let block = Block::default()
        .title(format!(" {} — {} ", file.kind.label(), file.name))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent_style())
        .style(Style::default().bg(ratatui::style::Color::Reset));
    let inner = block.inner(area);
    ratatui::widgets::Widget::render(block, area, buf);
    let text = vec![
        Line::from(Span::styled(
            format!("Opened {} ({})", file.name, file.id),
            theme::text_style(),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Milestone 2 will replace this placeholder with the full Docs/Sheets Reader & Comments view.",
            theme::dim_style(),
        )),
    ];
    ratatui::widgets::Widget::render(
        Paragraph::new(text).wrap(Wrap { trim: true }),
        Rect::new(
            inner.x + 1,
            inner.y + 1,
            inner.width.saturating_sub(2),
            inner.height.saturating_sub(2),
        ),
        buf,
    );
}

fn dashboard_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Dashboard Navigation",
            vec![
                HelpEntry::new("j / k / ↑ / ↓", "Move selection down / up"),
                HelpEntry::new("gg / G", "Jump to top / bottom"),
                HelpEntry::new("Ctrl+d / Ctrl+u", "Page down / up"),
                HelpEntry::new("1-4 / Tab / h / l", "Switch triage tabs"),
                HelpEntry::new("T", "Cycle type filter (All → Docs → Sheets)"),
                HelpEntry::new("Enter", "Open selected Doc or Sheet"),
            ],
        ),
        HelpSection::new(
            "Actions & Triage",
            vec![
                HelpEntry::new("/", "Search Drive (Docs & Sheets)"),
                HelpEntry::new("Esc", "Clear active search"),
                HelpEntry::new("n / N", "Create new Google Doc / Google Sheet"),
                HelpEntry::new("s", "Toggle Star via Drive API"),
                HelpEntry::new("z", "Snooze / Unsnooze locally"),
                HelpEntry::new("o / y", "Open in browser / Copy link (OSC 52)"),
                HelpEntry::new("r", "Refresh files & open comments"),
                HelpEntry::new("L", "Open Google OAuth login wizard"),
                HelpEntry::new("? / q", "Toggle Help / Quit"),
            ],
        ),
    ]
}
