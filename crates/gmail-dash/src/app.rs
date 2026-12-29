//! Application state, async background workers, event loop, and keybinding dispatch.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::cursor::MoveTo;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use dash_ui::ai::{
    discover_live_agy_panes, execute_agy_launch, fetch_agy_models, render_ai_chord_bar,
    AgyModalAction, AgyModalState, AgyModelEntry, AiChordItem, AiIntentModalState, AiIntentOutcome,
    LiveAgyPane,
};
use dash_ui::cross_dash::{
    build_target_args, classify_cross_dash_url, resolve_sibling_binary, spawn_in_kmux_tab,
    CrossDashTarget,
};
use dash_ui::focus::{should_sync_on_focus_gain, FocusState};
use dash_ui::footer::{DynamicFooter, FooterModel, Toast};
use dash_ui::modals::{
    open_url, DiscardAction, DiscardModal, ExitAction, ExitModal, HelpModal, LinkPickerAction,
    LinkPickerModal, OpenUrlStatus, EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, copy_to_clipboard,
    delete_kitty_images, emit_kitty_placements, emit_osc8_overlay_with_cursor,
    encode_kitty_delete_all_data, encode_kitty_delete_placements, encode_kitty_image,
    encode_kitty_transmit_png, enter_terminal, is_kitty, query_terminal_cell_size,
    restore_terminal, run_external_editor, set_notify_priority, set_pin_badge, set_pin_icon,
    set_tab_badge, set_window_title, HyperlinkRegistry, KittyPlacement,
};
use dash_ui::theme::{remap_buffer_to_latte, ThemeMode, ThemeWatcher};
use dash_ui::vi_input::{ViAction, ViMode};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::ai::{
    build_thread_agy_context, draft_reply, format_thread_transcript, has_multiple_recipients,
    revise_draft, summarize_thread, translate_nl_search, ThreadAiSummary, ThreadAiSummaryState,
};
use crate::auth::{
    load_token_manager, save_client_credentials_from_json, save_client_credentials_from_pair,
    start_login_session, ClientCredentials, SCOPE_GMAIL_SETTINGS_BASIC,
};
use crate::cache::CacheStore;
use crate::calendar::{CalendarClient, RsvpStatus};
use crate::config::{AppPaths, Config};
use crate::drive::{DriveActionResult, DriveClient};
use crate::gmail::{
    build_category_filter_request, build_filter_presets, merge_into_cache, sort_thread_ids_by_date,
    Draft, GmailClient, HistorySyncResult, Label, Message, Profile, Thread, ThreadFormat,
};
use crate::mime::build_gmail_raw;
use crate::parse::{thread_matches_body_query, ContentBlock};
use crate::people::{Contact, ContactDirectory, PeopleClient};
use crate::state::{AppState, CATEGORY_SEEN_DWELL_DURATION};
use crate::ui::composer::{ComposerAction, ComposerState};
use crate::ui::inbox::{
    inbox_footer_hints, render_inbox, InboxItem, InboxRenderContext, InboxViewState, TeaserPreview,
};
use crate::ui::login::{AuthSessionStatus, LoginModal, LoginModalAction, LoginStep};
use crate::ui::thread::{
    collect_thread_links, render_thread, thread_footer_hints, InlineImageMeta, ParsedMsgCache,
    ThreadRenderContext, ThreadViewState,
};
use crate::ui::{
    build_help_sections, format_participants, format_relative_sync, user_label_names,
    CreateFilterAction, CreateFilterModal, DocsReplyAction, DocsReplyModal, ImagePreviewOverlay,
    LabelPickerAction, LabelPickerModal, MoveCategoryAction, MoveCategoryModal, SearchModal,
    SearchModalAction,
};

/// Nerd Font `nf-md-email` (`󰇮`) icon for kitty-mux pinned tab pills.
pub const PIN_ICON_EMAIL: &str = "\u{f01ee}";

/// Format the OSC 2 window title for `gmail-dash` (`"gmail-dash"` or `"gmail-dash·N"`).
pub fn format_window_title(unread: usize) -> String {
    if unread == 0 {
        "gmail-dash".to_string()
    } else {
        format!("gmail-dash·{unread}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Inbox,
    ThreadDetail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppExit {
    Quit,
    Restart,
}

#[derive(Debug, Clone)]
pub enum InlineImageState {
    Loading,
    Loaded {
        kitty_id: u32,
        png_bytes: Arc<Vec<u8>>,
        width_px: u32,
        height_px: u32,
    },
    Failed,
}

#[derive(Debug, Clone)]
pub enum UndoAction {
    Archive(Vec<String>),
    Trash(Vec<String>),
    MarkRead(Vec<String>),
    MarkUnread(Vec<String>),
}

#[derive(Debug)]
pub enum AppEvent {
    ProfileLoaded(Profile),
    LabelsLoaded(Vec<Label>),
    TabThreadsLoaded {
        tab_name: String,
        thread_ids: Vec<String>,
        threads: Vec<Thread>,
        next_page_token: Option<String>,
        append: bool,
        is_search: bool,
    },
    TabSyncFailed {
        tab_name: String,
        message: String,
    },
    ThreadLoaded(Thread),
    HistorySynced {
        updated_threads: Vec<Thread>,
        deleted_thread_ids: Vec<String>,
        new_history_id: Option<String>,
    },
    HistoryExpired,
    ActionSucceeded {
        toast: String,
        updated_threads: Vec<Thread>,
        removed_ids: Vec<String>,
    },
    ActionFailed(String),
    DraftSaved {
        draft: Box<Draft>,
        toast: String,
    },
    DraftDeleted {
        thread_id: Option<String>,
        toast: String,
    },
    MessageSent {
        thread_id: Option<String>,
        toast: String,
    },
    CalendarRsvpDone {
        message: String,
        is_warning: bool,
    },
    DriveActionDone {
        message: String,
        is_warning: bool,
    },
    ContactsLoaded(Vec<Contact>),
    AttachmentReady {
        filename: String,
        mime_type: String,
        path: PathBuf,
        bytes: Vec<u8>,
    },
    InlineImageLoaded {
        src: String,
        png_bytes: Vec<u8>,
        width_px: u32,
        height_px: u32,
    },
    InlineImageFailed {
        src: String,
    },
    LoginSessionReady {
        auth_url: String,
        ssh_tunnel_cmd: String,
        port: u16,
    },
    LoginCompleted,
    LoginFailed(String),
    FilterScopeChecked(bool),
    FilterMatchCount {
        query: String,
        count: usize,
        thread_ids: Vec<String>,
    },
    AiSummaryReady {
        thread_id: String,
        latest_msg_id: String,
        summary: ThreadAiSummary,
    },
    AiSummaryFailed {
        thread_id: String,
        latest_msg_id: String,
        error: String,
    },
    AiDraftReplyReady {
        thread_id: String,
        msg_idx: usize,
        reply_all: bool,
        body: String,
    },
    AiReviseReady {
        body: String,
    },
    AiIntentFailed(String),
    AiNlSearchReady {
        query: String,
    },
    AiNlSearchFailed(String),
    AgyPanesLoaded(Vec<LiveAgyPane>),
    AgyModelsLoaded(Vec<AgyModelEntry>),
    SyncTaskDone,
}

#[derive(Debug, Clone)]
enum PendingAiIntent {
    DraftReply {
        thread_id: String,
        msg_idx: usize,
        reply_all: bool,
    },
    ReviseComposer,
}

pub struct App {
    pub config: Config,
    pub config_path: PathBuf,
    pub paths: AppPaths,
    pub state: AppState,
    pub cache: CacheStore,
    pub contacts: ContactDirectory,
    pub gmail: Option<GmailClient>,
    pub calendar: Option<CalendarClient>,
    pub drive: Option<DriveClient>,
    pub people: Option<PeopleClient>,

    pub screen: Screen,
    pub inbox: InboxViewState,
    pub thread_view: ThreadViewState,
    pub composer: ComposerState,
    pub parsed_cache: HashMap<String, ParsedMsgCache>,

    pub help_modal: HelpModal,
    pub exit_modal: ExitModal,
    pub discard_modal: DiscardModal,
    pub link_picker: LinkPickerModal,
    pub label_picker: LabelPickerModal,
    pub move_category: MoveCategoryModal,
    pub create_filter: CreateFilterModal,
    pub search_modal: SearchModal,
    pub docs_reply: DocsReplyModal,
    pub image_preview: ImagePreviewOverlay,
    pub login_modal: LoginModal,
    login_task: Option<tokio::task::JoinHandle<()>>,
    login_manual_tx: Option<tokio::sync::oneshot::Sender<String>>,
    pub ai_chord_pending: bool,
    pub ai_summaries: HashMap<String, ThreadAiSummaryState>,
    pub ai_intent_modal: AiIntentModalState,
    ai_intent_kind: Option<PendingAiIntent>,
    ai_intent_task: Option<tokio::task::JoinHandle<()>>,
    pub agy_modal: AgyModalState,

    pub undo_stack: Vec<UndoAction>,
    pub footer: FooterModel,
    pub theme_watcher: ThemeWatcher,
    pub hyperlinks: HyperlinkRegistry,
    pub kitty_supported: bool,
    pub inline_images: HashMap<String, InlineImageState>,
    pub next_kitty_image_id: u32,
    pub transmitted_kitty_ids: HashSet<u32>,
    pub had_kitty_placements: bool,
    pub cell_px: (u16, u16),
    image_fetch_sem: Arc<tokio::sync::Semaphore>,

    pub pending_syncs: usize,
    pub syncing_tabs: HashSet<String>,
    pub loading_more_tabs: HashSet<String>,
    pub tab_next_page_tokens: HashMap<String, Option<String>>,
    pub offline: bool,
    pub poll_interval_secs: u64,
    pub focus: FocusState,
    pub last_sync_at: Option<Instant>,
    pub category_dwell_started: Option<(String, Instant)>,
    pub category_dwell_recorded: bool,
    pub has_filter_scope: bool,
    pub last_badge_unread: Option<usize>,
    pub last_cursor_mode: Option<ViMode>,
    pub exit_requested: Option<AppExit>,
    pub needs_full_redraw: bool,

    event_tx: mpsc::UnboundedSender<AppEvent>,
    event_rx: mpsc::UnboundedReceiver<AppEvent>,
}

impl App {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        paths: AppPaths,
        initial_thread: Option<String>,
        offline: bool,
        poll_interval_secs: u64,
    ) -> Result<Self> {
        paths.ensure_dirs()?;
        let mut state = AppState::load(&paths.state_file).unwrap_or_default();
        if state.active_tab >= config.tabs.len() {
            state.active_tab = 0;
        }
        let cache = CacheStore::load(&paths)?;

        let mut contacts = ContactDirectory::from_contacts(cache.data.contacts.clone());
        let cached_threads: Vec<Thread> = cache.data.threads.values().cloned().collect();
        contacts.ingest_threads(&cached_threads);

        let (gmail, calendar, drive, people, auth_warning) = if offline {
            (None, None, None, None, None)
        } else {
            match load_token_manager(&config, &paths) {
                Ok(tm) => (
                    Some(GmailClient::new(tm.clone())),
                    Some(CalendarClient::new(tm.clone(), config.enable_calendar)),
                    Some(DriveClient::new(tm.clone(), config.enable_drive)),
                    Some(PeopleClient::new(tm, config.enable_contacts)),
                    None,
                ),
                Err(err) => (None, None, None, None, Some(err.to_string())),
            }
        };

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let mut footer = FooterModel::default();
        if let Some(warn) = auth_warning {
            footer.toast = Some(Toast::warning(format!("Offline/unauthenticated: {warn}")));
        }

        let mut app = Self {
            config,
            config_path,
            paths,
            state,
            cache,
            contacts,
            gmail,
            calendar,
            drive,
            people,
            screen: Screen::Inbox,
            inbox: InboxViewState::default(),
            thread_view: ThreadViewState::default(),
            composer: ComposerState::new(),
            parsed_cache: HashMap::new(),
            help_modal: HelpModal::new(build_help_sections()),
            exit_modal: ExitModal::for_app("gmail-dash"),
            discard_modal: DiscardModal::default(),
            link_picker: LinkPickerModal::default(),
            label_picker: LabelPickerModal::default(),
            move_category: MoveCategoryModal::default(),
            create_filter: CreateFilterModal::default(),
            search_modal: SearchModal::default(),
            docs_reply: DocsReplyModal::default(),
            image_preview: ImagePreviewOverlay::default(),
            login_modal: LoginModal::default(),
            login_task: None,
            login_manual_tx: None,
            ai_chord_pending: false,
            ai_summaries: HashMap::new(),
            ai_intent_modal: AiIntentModalState::default(),
            ai_intent_kind: None,
            ai_intent_task: None,
            agy_modal: AgyModalState::default(),
            undo_stack: Vec::new(),
            footer,
            theme_watcher: ThemeWatcher::new(),
            hyperlinks: HyperlinkRegistry::new(),
            kitty_supported: is_kitty(),
            inline_images: HashMap::new(),
            next_kitty_image_id: 1,
            transmitted_kitty_ids: HashSet::new(),
            had_kitty_placements: false,
            cell_px: query_terminal_cell_size(),
            image_fetch_sem: Arc::new(tokio::sync::Semaphore::new(4)),
            pending_syncs: 0,
            syncing_tabs: HashSet::new(),
            loading_more_tabs: HashSet::new(),
            tab_next_page_tokens: HashMap::new(),
            offline,
            poll_interval_secs,
            focus: FocusState::new(),
            last_sync_at: None,
            category_dwell_started: None,
            category_dwell_recorded: false,
            has_filter_scope: false,
            last_badge_unread: None,
            last_cursor_mode: None,
            exit_requested: None,
            needs_full_redraw: false,
            event_tx,
            event_rx,
        };

        if let Some(tid) = initial_thread {
            if let Some(t) = app.cache.data.threads.get(&tid).cloned() {
                app.open_thread_screen(&t);
            } else {
                app.thread_view.thread_id = tid.clone();
                app.screen = Screen::ThreadDetail;
                if !offline {
                    app.spawn_fetch_thread(tid);
                }
            }
        }

        app.init_terminal_pin();
        app.publish_badges(true);
        if !offline {
            if app.gmail.is_none() {
                app.open_login_modal();
            } else {
                app.spawn_initial_sync();
            }
        }
        Ok(app)
    }

    pub fn open_login_modal(&mut self) {
        self.cancel_login_task();
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let has_valid = ClientCredentials::load(&secret_path).is_ok();
        self.login_modal.open_wizard(
            secret_path.display().to_string(),
            has_valid,
            self.config.enable_calendar,
            self.config.enable_drive,
            self.config.enable_contacts,
            self.config.enable_filters,
        );
        if has_valid {
            self.spawn_login_session();
        }
    }

    fn cancel_login_task(&mut self) {
        self.login_manual_tx = None;
        if let Some(handle) = self.login_task.take() {
            handle.abort();
        }
    }

    fn spawn_login_session(&mut self) {
        self.cancel_login_task();
        self.login_modal.session = AuthSessionStatus::Starting;
        let config = self.config.clone();
        let paths = self.paths.clone();
        let tx = self.event_tx.clone();
        let (manual_tx, manual_rx) = tokio::sync::oneshot::channel();
        self.login_manual_tx = Some(manual_tx);
        self.login_task = Some(tokio::spawn(async move {
            match start_login_session(&config, &paths).await {
                Ok(session) => {
                    let _ = tx.send(AppEvent::LoginSessionReady {
                        auth_url: session.auth_url().to_string(),
                        ssh_tunnel_cmd: session.ssh_tunnel_cmd().to_string(),
                        port: session.port(),
                    });
                    match session.wait_and_complete_with_manual(manual_rx).await {
                        Ok(_) => {
                            let _ = tx.send(AppEvent::LoginCompleted);
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::LoginFailed(format!("{err:#}")));
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::LoginFailed(format!("{err:#}")));
                }
            }
        }));
    }

    pub fn save_state(&self) {
        let _ = self.state.save(&self.paths.state_file);
    }

    pub fn save_cache(&mut self) {
        self.cache.data.contacts = self.contacts.all_contacts();
        let _ = self.cache.save();
    }

    /// Run the main TUI event loop until quit/restart or termination signal.
    pub async fn run<B: ratatui::backend::Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        should_exit: Arc<AtomicBool>,
        should_restart: Arc<AtomicBool>,
    ) -> Result<AppExit> {
        let tick_rate = Duration::from_millis(80);

        loop {
            if should_exit.load(Ordering::Relaxed) {
                self.exit_requested = Some(AppExit::Quit);
                break;
            }
            if should_restart.load(Ordering::Relaxed) {
                self.exit_requested = Some(AppExit::Restart);
                break;
            }
            if self.exit_requested.is_some() {
                break;
            }

            // Drain async background events
            while let Ok(ev) = self.event_rx.try_recv() {
                self.handle_app_event(ev);
            }

            // Focus-aware adaptive background sync & category dwell-seen timer
            self.focus.tick();
            self.check_category_dwell();
            if !self.offline && self.poll_interval_secs > 0 && self.pending_syncs == 0 {
                let focused_active = Duration::from_secs(self.poll_interval_secs);
                let unfocused_idle =
                    Duration::from_secs(self.poll_interval_secs.saturating_mul(5).max(300));
                let interval = self.focus.sync_interval(focused_active, unfocused_idle);
                if self.last_sync_at.is_none_or(|t| t.elapsed() >= interval) {
                    self.last_sync_at = Some(Instant::now());
                    self.spawn_incremental_or_full_sync();
                }
            }

            // Poll theme file and update spinner/toast state
            let theme_mode = self.theme_watcher.poll();
            let any_ai_loading = self.ai_intent_modal.loading
                || self
                    .ai_summaries
                    .values()
                    .any(|s| matches!(s, ThreadAiSummaryState::Loading { .. }));
            self.footer.syncing = self.pending_syncs > 0 || any_ai_loading;
            if self.footer.syncing {
                self.footer.tick_spinner();
            }
            if self.ai_intent_modal.open {
                self.ai_intent_modal.tick();
            }
            if self.agy_modal.open {
                self.agy_modal.tick();
            }
            if self.login_modal.open {
                self.login_modal.tick();
            }
            if self.create_filter.open {
                self.create_filter.tick();
                if let Some(q) = self.create_filter.take_due_count_query() {
                    self.spawn_count_filter_matches(q);
                }
            }
            self.footer.prune_expired_toast();

            if self.needs_full_redraw {
                terminal.clear()?;
                self.needs_full_redraw = false;
            }

            // Draw frame
            self.hyperlinks.clear();
            let mut desired_cursor: Option<(u16, u16)> = None;
            let mut desired_vi_mode: Option<ViMode> = None;
            let mut visible_placements: Vec<KittyPlacement> = Vec::new();

            let completed = terminal.draw(|frame| {
                let area = frame.area();
                let (cursor, vmode, placements) = self.render_frame(area, frame.buffer_mut());
                desired_cursor = cursor;
                desired_vi_mode = vmode;
                visible_placements = placements;

                if let Some((cx, cy)) = cursor {
                    frame.set_cursor_position((cx, cy));
                }

                if theme_mode == ThemeMode::Light {
                    remap_buffer_to_latte(frame.buffer_mut());
                }
            })?;

            // Emit OSC 8 hyperlink overlay using the rendered buffer
            {
                let mut stdout = io::stdout();
                let _ = emit_osc8_overlay_with_cursor(
                    &mut stdout,
                    completed.buffer,
                    &self.hyperlinks,
                    desired_cursor,
                );

                // Emit inline Kitty Graphics placements when viewing ThreadDetail with no overlays
                if self.kitty_supported
                    && self.screen == Screen::ThreadDetail
                    && !self.has_overlay_open()
                    && !visible_placements.is_empty()
                {
                    for p in &visible_placements {
                        if !self.transmitted_kitty_ids.contains(&p.image_id) {
                            if let Some(png_bytes) = self.png_bytes_for_kitty_id(p.image_id) {
                                let seq = encode_kitty_transmit_png(p.image_id, &png_bytes);
                                let _ = stdout.write_all(seq.as_bytes());
                                self.transmitted_kitty_ids.insert(p.image_id);
                            }
                        }
                    }
                    let _ = emit_kitty_placements(&mut stdout, &visible_placements, desired_cursor);
                    self.had_kitty_placements = true;
                } else if self.had_kitty_placements {
                    let _ = stdout.write_all(encode_kitty_delete_placements().as_bytes());
                    let _ = stdout.flush();
                    self.had_kitty_placements = false;
                }

                // Emit Kitty graphics overlay if image preview is open
                if self.image_preview.open
                    && self.image_preview.is_image
                    && self.kitty_supported
                    && !self.image_preview.kitty_rendered
                {
                    if let Some(rect) = self.image_preview.last_rect {
                        if let Ok(seq) =
                            encode_kitty_image(&self.image_preview.bytes, rect.width, rect.height)
                        {
                            let _ = execute!(stdout, MoveTo(rect.x, rect.y));
                            let _ = stdout.write_all(seq.as_bytes());
                            let _ = stdout.flush();
                            self.image_preview.kitty_rendered = true;
                        }
                    }
                }

                // Update terminal cursor shape if Vi mode changed
                if desired_vi_mode != self.last_cursor_mode {
                    if let Some(mode) = desired_vi_mode {
                        let _ = dash_ui::vi_input::emit_cursor_shape(&mut stdout, mode);
                    }
                    self.last_cursor_mode = desired_vi_mode;
                }
            }

            // Poll terminal input events
            if event::poll(tick_rate)? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        let key = dash_ui::terminal::normalize_kitty_key_event(key);
                        self.focus.on_key_interaction();
                        self.handle_key(key);
                    }
                    Event::Paste(text) => {
                        self.focus.on_key_interaction();
                        self.handle_paste(&text);
                    }
                    Event::FocusGained => {
                        self.focus.on_focus_gained();
                        if !self.offline
                            && self.poll_interval_secs > 0
                            && self.pending_syncs == 0
                            && should_sync_on_focus_gain(self.last_sync_at, Duration::from_secs(60))
                        {
                            self.last_sync_at = Some(Instant::now());
                            self.spawn_incremental_or_full_sync();
                        }
                    }
                    Event::FocusLost => {
                        self.focus.on_focus_lost();
                    }
                    Event::Resize(_, _) => {
                        self.cell_px = query_terminal_cell_size();
                    }
                    _ => {}
                }
            }
        }

        self.cancel_login_task();
        self.save_state();
        self.save_cache();
        Ok(self.exit_requested.unwrap_or(AppExit::Quit))
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn has_overlay_open(&self) -> bool {
        self.help_modal.open
            || self.exit_modal.open
            || self.discard_modal.open
            || self.link_picker.open
            || self.search_modal.open
            || self.label_picker.open
            || self.move_category.open
            || self.create_filter.open
            || self.login_modal.open
            || self.docs_reply.open
            || self.image_preview.open
            || self.composer.open
            || self.ai_intent_modal.open
            || self.agy_modal.open
    }

    fn png_bytes_for_kitty_id(&self, kitty_id: u32) -> Option<Arc<Vec<u8>>> {
        self.inline_images.values().find_map(|st| match st {
            InlineImageState::Loaded {
                kitty_id: id,
                png_bytes,
                ..
            } if *id == kitty_id => Some(Arc::clone(png_bytes)),
            _ => None,
        })
    }

    fn clear_kitty_thread_images(&mut self) {
        if self.kitty_supported
            && (!self.transmitted_kitty_ids.is_empty() || self.had_kitty_placements)
        {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(encode_kitty_delete_all_data().as_bytes());
            let _ = stdout.flush();
        }
        self.transmitted_kitty_ids.clear();
        self.had_kitty_placements = false;
    }

    fn return_to_inbox(&mut self) {
        self.clear_kitty_thread_images();
        self.screen = Screen::Inbox;
        self.needs_full_redraw = true;
    }

    fn render_frame(
        &mut self,
        area: Rect,
        buf: &mut ratatui::buffer::Buffer,
    ) -> (Option<(u16, u16)>, Option<ViMode>, Vec<KittyPlacement>) {
        if area.height < 3 || area.width < 10 {
            return (None, None, Vec::new());
        }

        let composer_h = if self.composer.open {
            (area.height * 45 / 100).clamp(10, 20)
        } else {
            0
        };

        let layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(composer_h),
                Constraint::Length(2),
            ])
            .split(area);

        let main_area = layout[0];
        let composer_area = layout[1];
        let footer_area = layout[2];

        let mut cursor_pos: Option<(u16, u16)> = None;
        let mut active_vi_mode: Option<ViMode> = None;
        let mut kitty_placements: Vec<KittyPlacement> = Vec::new();

        match self.screen {
            Screen::Inbox => {
                let items = self.visible_inbox_items();
                let tab_counts = self.tab_unread_counts();
                let active_tab_name = self
                    .config
                    .tabs
                    .get(self.state.active_tab)
                    .map(|t| t.name.as_str())
                    .unwrap_or("Inbox");

                let unread_count = items
                    .iter()
                    .filter(|i| match i {
                        InboxItem::Thread(tid) => self
                            .cache
                            .data
                            .threads
                            .get(tid)
                            .is_some_and(Thread::is_unread),
                        _ => false,
                    })
                    .count();

                let pos = if items.is_empty() {
                    0
                } else {
                    (self.inbox.cursor + 1).min(items.len())
                };
                self.footer.summary = if let Some(ref sq) = self.inbox.server_search_query {
                    format!(
                        "Search \"{sq}\"  ·  {} of {}  ·  {}",
                        pos,
                        items.len(),
                        self.state.layout.label()
                    )
                } else {
                    format!(
                        "{pos} of {}  ·  {unread_count} unread  ·  {}",
                        items.len(),
                        self.state.layout.label()
                    )
                };
                self.footer.right_text = format_relative_sync(self.last_sync_at);
                self.footer.selected_count = self.inbox.selected_threads.len();

                let focused_item = items.get(self.inbox.cursor);
                let has_filter = !self.inbox.local_filter_query.is_empty()
                    || self.inbox.server_search_query.is_some()
                    || self.state.unread_only;
                self.footer.hints = if self.composer.open {
                    self.composer.footer_hints()
                } else {
                    inbox_footer_hints(
                        focused_item,
                        self.inbox.selected_threads.len(),
                        !self.undo_stack.is_empty(),
                        self.state.unread_only,
                        self.state.layout,
                        has_filter,
                        self.gmail.is_some() || self.offline,
                    )
                };

                let active_tab_key = if self.inbox.server_search_query.is_some() {
                    "__search__"
                } else {
                    active_tab_name
                };
                let loading_more = self.loading_more_tabs.contains(active_tab_key);
                let mut ctx = InboxRenderContext {
                    tabs: &self.config.tabs,
                    active_tab: self.state.active_tab,
                    tab_unread_counts: &tab_counts,
                    items: &items,
                    threads: &self.cache.data.threads,
                    labels: &self.cache.data.labels,
                    layout: self.state.layout,
                    unread_only: self.state.unread_only,
                    syncing: self.pending_syncs > 0,
                    loading_more,
                    cursor_visible: self.focus.cursor_visible,
                    state: &mut self.inbox,
                };
                if let Some(c) = render_inbox(main_area, buf, &mut ctx) {
                    cursor_pos = Some(c);
                    active_vi_mode = Some(self.inbox.local_filter_input.mode());
                }
            }
            Screen::ThreadDetail => {
                self.ensure_current_thread_parsed();
                if let Some(thread) = self.cache.data.threads.get(&self.thread_view.thread_id) {
                    let focused_msg = thread.messages.get(self.thread_view.focused_msg);
                    let focused_is_draft = focused_msg.is_some_and(Message::is_draft);
                    let parsed_focused = focused_msg.and_then(|m| self.parsed_cache.get(&m.id));
                    let focused_has_ics = parsed_focused.is_some_and(|p| p.ics.is_some());
                    let focused_has_docs = parsed_focused.is_some_and(|p| {
                        p.docs
                            .as_ref()
                            .is_some_and(|d| !d.is_share_notification && d.comment_id.is_some())
                    });
                    let focused_has_attachments =
                        parsed_focused.is_some_and(|p| !p.attachments.is_empty());

                    let inline_meta: HashMap<String, InlineImageMeta> = self
                        .inline_images
                        .iter()
                        .map(|(k, v)| {
                            let meta = match v {
                                InlineImageState::Loading => InlineImageMeta {
                                    kitty_id: None,
                                    width_px: 0,
                                    height_px: 0,
                                    is_loading: true,
                                },
                                InlineImageState::Loaded {
                                    kitty_id,
                                    width_px,
                                    height_px,
                                    ..
                                } => InlineImageMeta {
                                    kitty_id: Some(*kitty_id),
                                    width_px: *width_px,
                                    height_px: *height_px,
                                    is_loading: false,
                                },
                                InlineImageState::Failed => InlineImageMeta {
                                    kitty_id: None,
                                    width_px: 0,
                                    height_px: 0,
                                    is_loading: false,
                                },
                            };
                            (k.clone(), meta)
                        })
                        .collect();

                    self.thread_view.ai_summary =
                        self.ai_summaries.get(&self.thread_view.thread_id).cloned();

                    let mut ctx = ThreadRenderContext {
                        thread,
                        labels: &self.cache.data.labels,
                        reading_width: self.state.reading_width,
                        syncing: self.pending_syncs > 0,
                        spinner_tick: self.footer.spinner_tick,
                        parsed_cache: &self.parsed_cache,
                        inline_images: &inline_meta,
                        cell_px: self.cell_px,
                        hyperlinks: &mut self.hyperlinks,
                        state: &mut self.thread_view,
                    };
                    let (c, placements) = render_thread(main_area, buf, &mut ctx);
                    if let Some(c) = c {
                        cursor_pos = Some(c);
                        active_vi_mode = Some(self.thread_view.find_input.mode());
                    }
                    kitty_placements = placements;

                    self.footer.summary = format!(
                        "Msg {} of {}  ·  {}%  ·  W:{}",
                        (self.thread_view.focused_msg + 1).min(thread.messages.len()),
                        thread.messages.len(),
                        self.thread_view.scroll_percent(),
                        self.state.reading_width
                    );
                    self.footer.right_text = format_relative_sync(self.last_sync_at);
                    self.footer.selected_count = 0;
                    self.footer.hints = if self.composer.open {
                        self.composer.footer_hints()
                    } else {
                        thread_footer_hints(
                            focused_is_draft,
                            focused_has_ics,
                            focused_has_docs,
                            focused_has_attachments,
                            self.thread_view.has_wide_table,
                            !self.undo_stack.is_empty(),
                            !self.thread_view.find_query.is_empty(),
                        )
                    };
                } else {
                    self.footer.summary = "Loading thread...".to_string();
                    self.footer.hints = vec![dash_ui::footer::KeyHint::enabled("Esc", "Inbox")];
                }
            }
        }

        // Render docked composer at bottom
        if self.composer.open {
            if let Some(c) = self.composer.render(composer_area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.composer.active_input().mode());
            }
        }

        // Render 2-row DynamicFooter (with optional `q` AI-leader chord bar)
        ratatui::widgets::Widget::render(DynamicFooter::new(&self.footer), footer_area, buf);
        if self.ai_chord_pending {
            let items = self.active_ai_chord_items();
            render_ai_chord_bar(footer_area, buf, &items);
        }

        // Render floating modals on top
        if self.image_preview.open {
            self.image_preview.render(area, buf, self.kitty_supported);
        }
        if self.label_picker.open {
            self.label_picker.render(area, buf);
        }
        if self.move_category.open {
            self.move_category.render(area, buf);
        }
        if self.create_filter.open {
            if let Some(c) = self.create_filter.render(area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.create_filter.query_input.mode());
            }
        }
        if self.link_picker.open {
            self.link_picker.render(area, buf);
        }
        if self.search_modal.open {
            if let Some(c) = self.search_modal.render(area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.search_modal.input.mode());
            }
        }
        if self.docs_reply.open {
            if let Some(c) = self.docs_reply.render(area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.docs_reply.input.mode());
            }
        }
        if self.login_modal.open {
            if let Some(c) = self.login_modal.render(area, buf, &mut self.hyperlinks) {
                cursor_pos = Some(c);
                active_vi_mode = self.login_modal.active_vi_mode();
            }
        }
        if self.ai_intent_modal.open {
            if let Some(c) = self.ai_intent_modal.render(area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.ai_intent_modal.input.mode());
            } else {
                cursor_pos = None;
            }
        }
        if self.agy_modal.open {
            if let Some(c) = self.agy_modal.render(area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.agy_modal.prompt_input.mode());
            } else {
                cursor_pos = None;
            }
        }
        if self.discard_modal.open {
            self.discard_modal.render(area, buf);
            cursor_pos = None;
        }
        if self.exit_modal.open {
            self.exit_modal.render(area, buf);
            cursor_pos = None;
        }
        if self.help_modal.open {
            self.help_modal.render(area, buf);
            cursor_pos = None;
        }

        (cursor_pos, active_vi_mode, kitty_placements)
    }

    // -----------------------------------------------------------------------
    // Inbox Item Computation & Badges
    // -----------------------------------------------------------------------

    fn active_tab_name(&self) -> &str {
        self.config
            .tabs
            .get(self.state.active_tab)
            .map(|t| t.name.as_str())
            .unwrap_or("Primary")
    }

    fn visible_inbox_items(&self) -> Vec<InboxItem> {
        let mut items = Vec::new();

        // Dismissible teaser cards at top of Primary for category tabs (deduplicated against Primary)
        if self.inbox.server_search_query.is_none()
            && self.inbox.local_filter_query.is_empty()
            && self.active_tab_name().eq_ignore_ascii_case("Primary")
        {
            let primary_ids: HashSet<&str> = self
                .cache
                .data
                .tab_thread_ids
                .get("Primary")
                .map(|ids| ids.iter().map(String::as_str).collect())
                .unwrap_or_default();

            for target_tab in ["Updates", "Forums", "Social", "Promotions"] {
                let teaser_id = format!("teaser:{}", target_tab.to_ascii_lowercase());
                if self.state.is_teaser_dismissed(&teaser_id) {
                    continue;
                }
                if let Some(tids) = self.cache.data.tab_thread_ids.get(target_tab) {
                    let last_seen = self.state.category_last_seen(target_tab);
                    let mut unread_threads: Vec<&Thread> = tids
                        .iter()
                        .filter(|id| !primary_ids.contains(id.as_str()))
                        .filter_map(|id| self.cache.data.threads.get(id))
                        .filter(|t| t.is_unread())
                        .filter(|t| {
                            last_seen.is_none_or(|seen| t.latest_internal_date_ms() / 1000 > seen)
                        })
                        .collect();
                    if !unread_threads.is_empty() {
                        unread_threads
                            .sort_by_key(|t| std::cmp::Reverse(t.latest_internal_date_ms()));
                        let previews: Vec<TeaserPreview> = unread_threads
                            .iter()
                            .take(3)
                            .map(|t| TeaserPreview {
                                sender: format_participants(t),
                                subject: t.subject().to_string(),
                                snippet: t.snippet().to_string(),
                                internal_date_ms: t.latest_internal_date_ms(),
                                msg_count: t.messages.len(),
                                has_draft: t.has_draft(),
                                is_starred: t.is_starred(),
                                user_labels: user_label_names(t, &self.cache.data.labels, 2),
                            })
                            .collect();
                        items.push(InboxItem::Teaser {
                            id: teaser_id,
                            target_tab: target_tab.to_string(),
                            unread_count: unread_threads.len(),
                            previews,
                        });
                    }
                }
            }
        }

        let source_ids: Vec<String> = if self.inbox.server_search_query.is_some() {
            self.inbox.server_search_thread_ids.clone()
        } else {
            self.cache
                .data
                .tab_thread_ids
                .get(self.active_tab_name())
                .cloned()
                .unwrap_or_default()
        };

        let needle = self.inbox.local_filter_query.trim();
        let include_quotes = self.inbox.local_filter_include_quotes;
        let mut thread_ids: Vec<String> = source_ids
            .into_iter()
            .filter(|tid| {
                let Some(t) = self.cache.data.threads.get(tid) else {
                    return false;
                };
                if self.state.unread_only && !t.is_unread() {
                    return false;
                }
                if !needle.is_empty() && !thread_matches_body_query(t, needle, include_quotes) {
                    return false;
                }
                true
            })
            .collect();

        sort_thread_ids_by_date(&mut thread_ids, &self.cache.data.threads);

        for tid in thread_ids {
            items.push(InboxItem::Thread(tid));
        }

        items
    }

    fn tab_unread_counts(&self) -> Vec<usize> {
        self.config
            .tabs
            .iter()
            .map(|tab| {
                self.cache
                    .data
                    .tab_thread_ids
                    .get(&tab.name)
                    .map(|ids| {
                        ids.iter()
                            .filter(|id| {
                                self.cache
                                    .data
                                    .threads
                                    .get(*id)
                                    .is_some_and(Thread::is_unread)
                            })
                            .count()
                    })
                    .unwrap_or(0)
            })
            .collect()
    }

    fn init_terminal_pin(&self) {
        let mut stdout = io::stdout();
        let _ = set_pin_icon(&mut stdout, PIN_ICON_EMAIL);
        // Clear any stale non-pinned vars so we never render duplicate badges or invalid priority
        let _ = set_tab_badge(&mut stdout, "");
        let _ = set_notify_priority(&mut stdout, "");
        let _ = set_window_title(&mut stdout, "gmail-dash");
    }

    fn publish_badges(&mut self, force: bool) {
        let unread = self
            .cache
            .data
            .tab_thread_ids
            .get(&self.config.badge_tab)
            .map(|ids| {
                ids.iter()
                    .filter(|id| {
                        self.cache
                            .data
                            .threads
                            .get(*id)
                            .is_some_and(Thread::is_unread)
                    })
                    .count()
            })
            .unwrap_or(0);

        if !force && self.last_badge_unread == Some(unread) {
            return;
        }
        self.last_badge_unread = Some(unread);

        let badge = if unread > 0 {
            unread.to_string()
        } else {
            String::new()
        };
        let title = format_window_title(unread);

        // Only publish `pin_badge` (never `tab_badge` or `"normal"` `notify_priority`).
        let mut stdout = io::stdout();
        let _ = set_pin_badge(&mut stdout, &badge);
        let _ = set_window_title(&mut stdout, &title);
    }

    fn ensure_current_thread_parsed(&mut self) {
        if let Some(thread) = self.cache.data.threads.get(&self.thread_view.thread_id) {
            for msg in &thread.messages {
                if !self.parsed_cache.contains_key(&msg.id) {
                    self.parsed_cache
                        .insert(msg.id.clone(), ParsedMsgCache::from_message(msg));
                }
            }
        }
    }

    fn open_thread_screen(&mut self, thread: &Thread) {
        let tid = thread.id.clone();
        self.clear_kitty_thread_images();
        self.thread_view.open_thread(thread);
        self.screen = Screen::ThreadDetail;
        self.needs_full_redraw = true;
        self.ensure_current_thread_parsed();
        self.spawn_inline_images_for_current_thread();

        // Mark as read on open if unread (skip remote mutation in offline mode)
        if !self.offline && thread.is_unread() {
            self.apply_mark_read(vec![tid.clone()], true);
        }

        // Lazy-hydrate full thread bodies if only metadata is cached
        if !self.offline && !thread.has_full_bodies() {
            self.spawn_fetch_thread(tid);
        }
    }

    fn spawn_inline_images_for_current_thread(&mut self) {
        if !self.kitty_supported || !self.config.inline_images || self.offline {
            return;
        }
        let Some(thread) = self
            .cache
            .data
            .threads
            .get(&self.thread_view.thread_id)
            .cloned()
        else {
            return;
        };

        fn collect_image_srcs(blocks: &[ContentBlock], out: &mut Vec<String>) {
            for b in blocks {
                match b {
                    ContentBlock::Image { src, .. } if !src.is_empty() => out.push(src.clone()),
                    ContentBlock::BlockQuote(inner) => collect_image_srcs(inner, out),
                    _ => {}
                }
            }
        }

        struct CidFetchInfo {
            msg_id: String,
            att_id: Option<String>,
            inline_data: Option<Vec<u8>>,
        }

        // Collect (src, optional cid attachment info) from expanded messages
        let mut to_fetch: Vec<(String, Option<CidFetchInfo>)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for (idx, msg) in thread.messages.iter().enumerate() {
            if !self.thread_view.expanded_msgs.contains(&idx) {
                continue;
            }
            let Some(cached) = self.parsed_cache.get(&msg.id) else {
                continue;
            };
            let mut srcs = Vec::new();
            collect_image_srcs(&cached.parsed.blocks, &mut srcs);
            for src in srcs {
                if self.inline_images.contains_key(&src) || !seen.insert(src.clone()) {
                    continue;
                }
                let cid_info = if let Some(cid_raw) = src.strip_prefix("cid:") {
                    let cid_norm = cid_raw.trim().trim_matches(|c| c == '<' || c == '>');
                    cached.attachments.iter().find_map(|att| {
                        let att_cid = att
                            .content_id
                            .as_deref()?
                            .trim()
                            .trim_matches(|c| c == '<' || c == '>');
                        if att_cid.eq_ignore_ascii_case(cid_norm) {
                            Some(CidFetchInfo {
                                msg_id: msg.id.clone(),
                                att_id: att.attachment_id.clone(),
                                inline_data: att.inline_data.clone(),
                            })
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
                to_fetch.push((src, cid_info));
            }
        }

        for (src, cid_info) in to_fetch {
            self.inline_images
                .insert(src.clone(), InlineImageState::Loading);
            let cache_path = self.cache.image_cache_path(&src);
            let images_dir = self.cache.images_dir();
            let gmail = self.gmail.clone();
            let sem = Arc::clone(&self.image_fetch_sem);
            let tx = self.event_tx.clone();

            tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    let _ = tx.send(AppEvent::InlineImageFailed { src });
                    return;
                };

                // 1. Check disk cache first
                if cache_path.exists() {
                    let cp = cache_path.clone();
                    let cached_res = tokio::task::spawn_blocking(move || {
                        let bytes = std::fs::read(&cp).ok()?;
                        let (w, h) = image::image_dimensions(&cp).ok()?;
                        if w > 0 && h > 0 {
                            Some((bytes, w, h))
                        } else {
                            None
                        }
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some((png_bytes, width_px, height_px)) = cached_res {
                        let _ = tx.send(AppEvent::InlineImageLoaded {
                            src,
                            png_bytes,
                            width_px,
                            height_px,
                        });
                        return;
                    }
                }

                // 2. Fetch raw bytes (cid: attachment or http(s) remote image)
                let raw_bytes: Option<Vec<u8>> = if src.starts_with("cid:") {
                    match cid_info {
                        Some(CidFetchInfo {
                            inline_data: Some(inline),
                            ..
                        }) => Some(inline),
                        Some(CidFetchInfo {
                            msg_id,
                            att_id: Some(att_id),
                            inline_data: None,
                        }) => match gmail {
                            Some(g) => g
                                .get_attachment(&msg_id, &att_id)
                                .await
                                .ok()
                                .map(|d| d.data),
                            None => None,
                        },
                        _ => None,
                    }
                } else if src.starts_with("https://") || src.starts_with("http://") {
                    const MAX_BYTES: usize = 5 * 1024 * 1024;
                    let client = reqwest::Client::builder()
                        .timeout(Duration::from_secs(8))
                        .build()
                        .ok();
                    if let Some(client) = client {
                        match client
                            .get(&src)
                            .header(reqwest::header::ACCEPT, "image/*")
                            .send()
                            .await
                        {
                            Ok(mut resp) if resp.status().is_success() => {
                                let content_len = resp.content_length().unwrap_or(0);
                                if content_len as usize > MAX_BYTES {
                                    None
                                } else {
                                    let mut buf = Vec::new();
                                    let mut ok = true;
                                    while let Ok(Some(chunk)) = resp.chunk().await {
                                        if buf.len() + chunk.len() > MAX_BYTES {
                                            ok = false;
                                            break;
                                        }
                                        buf.extend_from_slice(&chunk);
                                    }
                                    if ok && !buf.is_empty() {
                                        Some(buf)
                                    } else {
                                        None
                                    }
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                let Some(raw) = raw_bytes else {
                    let _ = tx.send(AppEvent::InlineImageFailed { src });
                    return;
                };

                // 3. Decode, downscale if width > 1000, encode PNG, and persist to disk cache
                let cp = cache_path.clone();
                let idir = images_dir.clone();
                let decoded = tokio::task::spawn_blocking(move || {
                    let mut img = image::load_from_memory(&raw).ok()?;
                    if img.width() > 1000 {
                        let new_h = ((u64::from(img.height()) * 1000) / u64::from(img.width()))
                            .max(1) as u32;
                        img = img.resize(1000, new_h, image::imageops::FilterType::Triangle);
                    }
                    let (w, h) = (img.width(), img.height());
                    if w == 0 || h == 0 {
                        return None;
                    }
                    let mut png_bytes = Vec::new();
                    img.write_to(
                        &mut std::io::Cursor::new(&mut png_bytes),
                        image::ImageFormat::Png,
                    )
                    .ok()?;
                    let _ = std::fs::create_dir_all(&idir);
                    let _ = std::fs::write(&cp, &png_bytes);
                    Some((png_bytes, w, h))
                })
                .await
                .ok()
                .flatten();

                match decoded {
                    Some((png_bytes, width_px, height_px)) => {
                        let _ = tx.send(AppEvent::InlineImageLoaded {
                            src,
                            png_bytes,
                            width_px,
                            height_px,
                        });
                    }
                    None => {
                        let _ = tx.send(AppEvent::InlineImageFailed { src });
                    }
                }
            });
        }
    }

    // -----------------------------------------------------------------------
    // Input Handling
    // -----------------------------------------------------------------------

    fn handle_key(&mut self, key: KeyEvent) {
        // 0. ExitModal (handles 2nd Ctrl-c -> Quit cleanly) & global 1st Ctrl-c -> ExitModal
        if self.exit_modal.open {
            match self.exit_modal.handle_key(key) {
                ExitAction::Quit => self.exit_requested = Some(AppExit::Quit),
                ExitAction::Restart => self.exit_requested = Some(AppExit::Restart),
                ExitAction::Cancel | ExitAction::None => {}
            }
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            if self.ai_intent_modal.open {
                self.cancel_ai_intent_modal();
                return;
            }
            if self.agy_modal.open {
                self.agy_modal.close();
                return;
            }
            self.ai_chord_pending = false;
            self.exit_modal.open();
            return;
        }

        // 1. Modals take top priority
        if self.help_modal.open {
            self.help_modal.handle_key(key);
            return;
        }
        if self.ai_intent_modal.open {
            match self.ai_intent_modal.handle_key(key) {
                AiIntentOutcome::Submit(intent) => self.submit_ai_intent(intent),
                AiIntentOutcome::Cancel => self.cancel_ai_intent_modal(),
                AiIntentOutcome::None => {}
            }
            return;
        }
        if self.agy_modal.open {
            match self.agy_modal.handle_key(key) {
                AgyModalAction::Launch(req) => {
                    let (ok, msg) = execute_agy_launch(&req);
                    self.footer.toast = Some(if ok {
                        Toast::info(format!("✦ {msg}"))
                    } else {
                        Toast::error(msg)
                    });
                }
                AgyModalAction::EditPromptInExternalEditor => {
                    self.edit_agy_modal_prompt_in_editor();
                }
                AgyModalAction::Close | AgyModalAction::None => {}
            }
            return;
        }
        if self.login_modal.open {
            let action = self.login_modal.handle_key(key);
            self.handle_login_modal_action(action);
            return;
        }
        if self.discard_modal.open {
            match self.discard_modal.handle_key(key) {
                DiscardAction::Discard => self.composer.close(),
                DiscardAction::Cancel | DiscardAction::None => {}
            }
            return;
        }
        if self.image_preview.open {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('i') => {
                    if self.kitty_supported {
                        let _ = delete_kitty_images(&mut io::stdout());
                    }
                    self.image_preview.close();
                    self.needs_full_redraw = true;
                }
                KeyCode::Enter => {
                    let path_str = self.image_preview.path.to_string_lossy().to_string();
                    match open_url(&path_str, self.config.open_command.as_deref()) {
                        OpenUrlStatus::Opened { command } => {
                            self.footer.toast = Some(Toast::info(format!("Opened with {command}")));
                        }
                        OpenUrlStatus::Fallback { url, reason } => {
                            self.footer.toast =
                                Some(Toast::warning(format!("Saved at {url} ({reason})")));
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if self.link_picker.open {
            match self.link_picker.handle_key(key) {
                LinkPickerAction::Open(url) => self.dispatch_cross_dash_url(&url, false),
                LinkPickerAction::OpenNewTab(url) => self.dispatch_cross_dash_url(&url, true),
                LinkPickerAction::OpenInBrowser(url) => self.open_link_in_browser(&url),
                LinkPickerAction::Copy(url) => {
                    self.footer.toast = Some(Toast::success(format!("Copied URL: {url}")));
                }
                LinkPickerAction::Close | LinkPickerAction::None => {}
            }
            return;
        }
        if self.label_picker.open {
            if let LabelPickerAction::Apply {
                thread_ids,
                add,
                remove,
            } = self.label_picker.handle_key(key)
            {
                self.spawn_modify_labels(thread_ids, add, remove);
            }
            return;
        }
        if self.move_category.open {
            match self.move_category.handle_key(key) {
                MoveCategoryAction::MoveOnly {
                    thread_ids,
                    target_name,
                    target_label,
                } => {
                    self.spawn_move_category(thread_ids, target_name, target_label);
                }
                MoveCategoryAction::ProceedToFilter {
                    thread_ids,
                    target_name,
                    target_label,
                } => {
                    let presets = thread_ids
                        .first()
                        .and_then(|id| self.cache.data.threads.get(id))
                        .map(build_filter_presets)
                        .unwrap_or_default();
                    self.create_filter.open_for(
                        thread_ids,
                        target_name,
                        target_label,
                        presets,
                        self.has_filter_scope,
                    );
                }
                MoveCategoryAction::Close | MoveCategoryAction::None => {}
            }
            return;
        }
        if self.create_filter.open {
            if let CreateFilterAction::Submit {
                thread_ids,
                target_name,
                target_label,
                query,
                apply_existing,
                matching_thread_ids,
            } = self.create_filter.handle_key(key)
            {
                self.spawn_create_filter_and_move(
                    thread_ids,
                    target_name,
                    target_label,
                    query,
                    apply_existing,
                    matching_thread_ids,
                );
            }
            return;
        }
        if self.search_modal.open {
            if let SearchModalAction::Submit(query) =
                self.search_modal
                    .handle_key(key, &self.state.search_history, &self.contacts)
            {
                self.state.push_search_history(&query);
                self.save_state();
                self.inbox.server_search_query = Some(query.clone());
                self.inbox.server_search_thread_ids.clear();
                self.tab_next_page_tokens.remove("__search__");
                self.inbox.cursor = 0;
                self.inbox.scroll = 0;
                self.return_to_inbox();
                self.spawn_search_threads(query);
            }
            return;
        }
        if self.docs_reply.open {
            if let DocsReplyAction::Submit {
                file_id,
                comment_id,
                content,
            } = self.docs_reply.handle_key(key)
            {
                self.spawn_drive_reply(file_id, comment_id, content);
            }
            return;
        }

        // 2. Docked Composer
        if self.composer.open {
            match self.composer.handle_key(key, &self.contacts) {
                ComposerAction::Send => self.action_composer_send(),
                ComposerAction::SaveDraft => self.action_composer_save_draft(),
                ComposerAction::OpenExternalEditor => {
                    self.clear_kitty_thread_images();
                    let editor = self.config.effective_editor();
                    match self.composer.edit_in_external_editor(Some(&editor)) {
                        Ok(()) => {
                            self.needs_full_redraw = true;
                            self.footer.toast = Some(Toast::info("Reloaded draft from editor"));
                        }
                        Err(err) => {
                            self.needs_full_redraw = true;
                            self.footer.toast = Some(Toast::error(format!("Editor error: {err}")));
                        }
                    }
                }
                ComposerAction::OpenAiRevise => {
                    let subj = self.composer.subject.text();
                    self.ai_intent_kind = Some(PendingAiIntent::ReviseComposer);
                    self.ai_intent_modal.open_new(
                        "Revise Draft",
                        Some(format!("Subject: {subj}")),
                        "How should AI revise this draft? (empty = polish)",
                    );
                }
                ComposerAction::RequestClose => {
                    if self.composer.dirty {
                        self.discard_modal
                            .open_with_message("Discard unsaved email draft?");
                    } else {
                        self.composer.close();
                    }
                }
                ComposerAction::None => {}
            }
            return;
        }

        // 3. Global Help shortcut when no text input is active
        let typing = (self.screen == Screen::Inbox && self.inbox.local_filter_active)
            || (self.screen == Screen::ThreadDetail && self.thread_view.find_active);
        if !typing && key.code == KeyCode::Char('?') {
            self.help_modal.toggle();
            return;
        }

        // 3b. Active `q` AI-leader chord dispatch
        if self.ai_chord_pending {
            self.ai_chord_pending = false;
            self.handle_ai_chord_key(key);
            return;
        }

        // 4. Screen-specific dispatch
        match self.screen {
            Screen::Inbox => self.handle_inbox_key(key),
            Screen::ThreadDetail => self.handle_thread_key(key),
        }
    }

    fn handle_inbox_key(&mut self, key: KeyEvent) {
        if self.inbox.local_filter_active {
            // Tab toggles between local Query Mode and `✦ NL Mode`
            if key.code == KeyCode::Tab {
                self.inbox.nl_search_mode = !self.inbox.nl_search_mode;
                if self.inbox.nl_search_mode {
                    self.inbox.local_filter_query.clear();
                } else {
                    self.inbox.local_filter_query = self.inbox.local_filter_input.text();
                }
                self.inbox.cursor = 0;
                self.inbox.scroll = 0;
                return;
            }
            // A-q or C-t toggles searching inside quoted text (in local Query mode)
            if !self.inbox.nl_search_mode
                && ((key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('q'))
                    || (key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('t')))
            {
                self.inbox.local_filter_include_quotes = !self.inbox.local_filter_include_quotes;
                self.inbox.cursor = 0;
                self.inbox.scroll = 0;
                return;
            }
            match self.inbox.local_filter_input.handle_key(key) {
                ViAction::Submit => {
                    let text = self.inbox.local_filter_input.text();
                    self.inbox.local_filter_active = false;
                    self.inbox.cursor = 0;
                    self.inbox.scroll = 0;
                    if self.inbox.nl_search_mode {
                        self.inbox.nl_search_mode = false;
                        self.inbox.local_filter_query.clear();
                        let trimmed = text.trim().to_string();
                        if !trimmed.is_empty() {
                            self.spawn_ai_nl_search(trimmed);
                        }
                    } else {
                        self.inbox.local_filter_query = text;
                    }
                }
                ViAction::Escape => {
                    self.inbox.local_filter_active = false;
                    self.inbox.nl_search_mode = false;
                    self.inbox.local_filter_input.clear();
                    self.inbox.local_filter_query.clear();
                    self.inbox.cursor = 0;
                    self.inbox.scroll = 0;
                }
                ViAction::Handled | ViAction::Ignored => {
                    if !self.inbox.nl_search_mode {
                        self.inbox.local_filter_query = self.inbox.local_filter_input.text();
                        self.inbox.cursor = 0;
                        self.inbox.scroll = 0;
                    }
                }
            }
            return;
        }

        let items = self.visible_inbox_items();
        let len = items.len();

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('x') {
            for item in &items {
                if let InboxItem::Thread(tid) = item {
                    self.inbox.selected_threads.insert(tid.clone());
                }
            }
            return;
        }

        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 && self.inbox.cursor + 1 < len {
                    self.inbox.cursor += 1;
                }
                self.maybe_load_older_threads(len);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.inbox.cursor = self.inbox.cursor.saturating_sub(1);
            }
            KeyCode::Char('d') | KeyCode::PageDown => {
                if len > 0 {
                    self.inbox.cursor = (self.inbox.cursor + 10).min(len - 1);
                }
                self.maybe_load_older_threads(len);
            }
            KeyCode::Char('u') | KeyCode::PageUp => {
                self.inbox.cursor = self.inbox.cursor.saturating_sub(10);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.inbox.cursor = 0;
                self.inbox.scroll = 0;
            }
            KeyCode::Char('G') | KeyCode::End => {
                if len > 0 {
                    self.inbox.cursor = len - 1;
                }
                self.maybe_load_older_threads(len);
            }
            KeyCode::Char('.') => {
                // Jump to next unread thread
                if len > 0 {
                    for offset in 1..=len {
                        let idx = (self.inbox.cursor + offset) % len;
                        if let Some(InboxItem::Thread(tid)) = items.get(idx) {
                            if self
                                .cache
                                .data
                                .threads
                                .get(tid)
                                .is_some_and(Thread::is_unread)
                            {
                                self.inbox.cursor = idx;
                                break;
                            }
                        }
                    }
                }
            }
            KeyCode::Enter => {
                if let Some(item) = items.get(self.inbox.cursor) {
                    match item {
                        InboxItem::Teaser { target_tab, .. } => {
                            if let Some(idx) = self
                                .config
                                .tabs
                                .iter()
                                .position(|t| t.name.eq_ignore_ascii_case(target_tab))
                            {
                                self.switch_tab(idx);
                            }
                        }
                        InboxItem::Thread(tid) => {
                            if let Some(t) = self.cache.data.threads.get(tid).cloned() {
                                self.open_thread_screen(&t);
                            }
                        }
                    }
                }
            }
            KeyCode::Char('D') => {
                if let Some(InboxItem::Teaser { id, target_tab, .. }) = items.get(self.inbox.cursor)
                {
                    self.state.dismiss_teaser(id.clone());
                    self.save_state();
                    self.footer.toast = Some(Toast::info(format!("Dismissed {target_tab} teaser")));
                }
            }
            KeyCode::Char(c @ '1'..='8') => {
                let idx = (c as usize) - ('1' as usize);
                if idx < self.config.tabs.len() {
                    self.switch_tab(idx);
                }
            }
            KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => {
                if !self.config.tabs.is_empty() {
                    let next = (self.state.active_tab + 1) % self.config.tabs.len();
                    self.switch_tab(next);
                }
            }
            KeyCode::BackTab | KeyCode::Char('h') | KeyCode::Left => {
                if !self.config.tabs.is_empty() {
                    let prev = (self.state.active_tab + self.config.tabs.len() - 1)
                        % self.config.tabs.len();
                    self.switch_tab(prev);
                }
            }
            KeyCode::Char('v') => {
                self.state.layout = self.state.layout.next();
                self.save_state();
                self.footer.toast = Some(Toast::info(format!(
                    "Layout: {}",
                    self.state.layout.label()
                )));
            }
            KeyCode::Char('f') => {
                self.state.unread_only = !self.state.unread_only;
                self.inbox.cursor = 0;
                self.inbox.scroll = 0;
                self.save_state();
            }
            KeyCode::Char('/') => {
                self.inbox.local_filter_active = true;
                self.inbox.local_filter_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('S') => {
                let initial = self.inbox.server_search_query.clone().unwrap_or_default();
                self.search_modal.open_with(&initial);
            }
            KeyCode::Char('n') => {
                self.composer.open_new();
            }
            KeyCode::Char('q') => {
                self.ai_chord_pending = true;
            }
            KeyCode::Char('r') => {
                if let Some(InboxItem::Thread(tid)) = items.get(self.inbox.cursor) {
                    if let Some(t) = self.cache.data.threads.get(tid).cloned() {
                        if !self.offline && !t.has_full_bodies() {
                            self.spawn_fetch_thread(t.id.clone());
                        }
                        if let Some(latest) = t.latest_message() {
                            self.composer.open_reply(
                                &t.id,
                                latest,
                                false,
                                self.cache.data.profile_email.as_deref(),
                            );
                        }
                    }
                }
            }
            KeyCode::Char('x') => {
                if let Some(InboxItem::Thread(tid)) = items.get(self.inbox.cursor) {
                    if !self.inbox.selected_threads.remove(tid) {
                        self.inbox.selected_threads.insert(tid.clone());
                    }
                    if self.inbox.cursor + 1 < len {
                        self.inbox.cursor += 1;
                    }
                }
            }
            KeyCode::Char('X') => {
                self.inbox.selected_threads.clear();
            }
            KeyCode::Char('A') => {
                let targets = self.target_inbox_thread_ids(&items);
                if !targets.is_empty() {
                    self.apply_archive(targets);
                }
            }
            KeyCode::Char('#') => {
                let targets = self.target_inbox_thread_ids(&items);
                if !targets.is_empty() {
                    self.apply_trash(targets);
                }
            }
            KeyCode::Char('*') => {
                let targets = self.target_inbox_thread_ids(&items);
                if !targets.is_empty() {
                    let any_unstarred = targets.iter().any(|id| {
                        self.cache
                            .data
                            .threads
                            .get(id)
                            .is_some_and(|t| !t.is_starred())
                    });
                    self.apply_star(targets, any_unstarred);
                }
            }
            KeyCode::Char('m') => {
                let targets = self.target_inbox_thread_ids(&items);
                if !targets.is_empty() {
                    let any_unread = targets.iter().any(|id| {
                        self.cache
                            .data
                            .threads
                            .get(id)
                            .is_some_and(Thread::is_unread)
                    });
                    self.apply_mark_read(targets, any_unread);
                }
            }
            KeyCode::Char('c') => {
                let targets = self.target_inbox_thread_ids(&items);
                if !targets.is_empty() {
                    self.move_category.open_for_threads(targets);
                }
            }
            KeyCode::Char('C') => {
                let targets = self.target_inbox_thread_ids(&items);
                if let Some(first) = targets.first() {
                    let current = self
                        .cache
                        .data
                        .threads
                        .get(first)
                        .map(Thread::all_label_ids)
                        .unwrap_or_default();
                    self.label_picker
                        .open_for_threads(targets, &current, &self.cache.data.labels);
                }
            }
            KeyCode::Char('U') => {
                self.apply_undo();
            }
            KeyCode::Char('O') => {
                if let Some(InboxItem::Thread(tid)) = items.get(self.inbox.cursor) {
                    if let Some(t) = self.cache.data.threads.get(tid).cloned() {
                        for m in &t.messages {
                            self.parsed_cache
                                .entry(m.id.clone())
                                .or_insert_with(|| ParsedMsgCache::from_message(m));
                        }
                        let links = collect_thread_links(&t, &self.parsed_cache);
                        self.link_picker.open_with_links(links);
                    }
                }
            }
            KeyCode::Char('y') => {
                if let Some(InboxItem::Thread(tid)) = items.get(self.inbox.cursor) {
                    let _ = copy_to_clipboard(tid);
                    self.footer.toast = Some(Toast::success(format!("Copied thread ID: {tid}")));
                }
            }
            KeyCode::Char('R') => {
                if self.offline {
                    self.footer.toast = Some(Toast::info("Offline mode — sync disabled"));
                } else {
                    self.spawn_full_sync();
                    self.footer.toast = Some(Toast::info("Syncing Gmail..."));
                }
            }
            KeyCode::Char('L') => {
                self.open_login_modal();
            }
            KeyCode::Esc => {
                if !self.inbox.local_filter_query.is_empty() {
                    self.inbox.local_filter_query.clear();
                    self.inbox.local_filter_input.clear();
                    self.inbox.cursor = 0;
                    self.inbox.scroll = 0;
                } else if self.inbox.server_search_query.is_some() {
                    self.inbox.server_search_query = None;
                    self.inbox.server_search_thread_ids.clear();
                    self.inbox.cursor = 0;
                    self.inbox.scroll = 0;
                } else if !self.inbox.selected_threads.is_empty() {
                    self.inbox.selected_threads.clear();
                } else {
                    self.exit_modal.open();
                }
            }
            _ => {}
        }
    }

    fn handle_thread_key(&mut self, key: KeyEvent) {
        if self.thread_view.find_active {
            match self.thread_view.find_input.handle_key(key) {
                ViAction::Submit => {
                    self.thread_view.find_query = self.thread_view.find_input.text();
                    self.thread_view.find_active = false;
                    self.thread_view.find_match_idx = 0;
                    if let Some(&line) = self.thread_view.find_match_lines.first() {
                        self.thread_view.scroll = line;
                    }
                }
                ViAction::Escape => {
                    self.thread_view.find_active = false;
                    self.thread_view.find_input.clear();
                    self.thread_view.find_query.clear();
                    self.thread_view.find_match_lines.clear();
                }
                ViAction::Handled | ViAction::Ignored => {
                    self.thread_view.find_query = self.thread_view.find_input.text();
                }
            }
            return;
        }

        // Ctrl-j / Ctrl-k next/prev thread
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('j') => {
                    self.step_adjacent_thread(1);
                    return;
                }
                KeyCode::Char('k') => {
                    self.step_adjacent_thread(-1);
                    return;
                }
                _ => {}
            }
        }

        let thread = self
            .cache
            .data
            .threads
            .get(&self.thread_view.thread_id)
            .cloned();
        let msg_count = thread.as_ref().map_or(0, |t| t.messages.len());
        let focused_msg = thread
            .as_ref()
            .and_then(|t| t.messages.get(self.thread_view.focused_msg))
            .cloned();
        let focused_parsed = focused_msg
            .as_ref()
            .and_then(|m| self.parsed_cache.get(&m.id))
            .cloned();

        let half = (self.thread_view.viewport_height / 2).max(4);

        match key.code {
            KeyCode::Esc => {
                if !self.thread_view.find_query.is_empty() {
                    self.thread_view.find_query.clear();
                    self.thread_view.find_match_lines.clear();
                } else {
                    self.return_to_inbox();
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.thread_view.scroll_down(1),
            KeyCode::Char('k') | KeyCode::Up => self.thread_view.scroll_up(1),
            KeyCode::Char('d') => self.thread_view.scroll_down(half),
            KeyCode::Char('u') => self.thread_view.scroll_up(half),
            KeyCode::Char('g') => self.thread_view.scroll = 0,
            KeyCode::Char('G') => self.thread_view.scroll = self.thread_view.scroll_max(),
            KeyCode::Char('/') => {
                self.thread_view.find_active = true;
                self.thread_view.find_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('n') => {
                if !self.thread_view.find_query.is_empty()
                    && !self.thread_view.find_match_lines.is_empty()
                {
                    self.thread_view.find_match_idx = (self.thread_view.find_match_idx + 1)
                        % self.thread_view.find_match_lines.len();
                    self.thread_view.scroll =
                        self.thread_view.find_match_lines[self.thread_view.find_match_idx];
                } else if msg_count > 0 && self.thread_view.focused_msg + 1 < msg_count {
                    self.thread_view
                        .jump_to_message(self.thread_view.focused_msg + 1);
                }
            }
            KeyCode::Char('N') => {
                if !self.thread_view.find_query.is_empty()
                    && !self.thread_view.find_match_lines.is_empty()
                {
                    let len = self.thread_view.find_match_lines.len();
                    self.thread_view.find_match_idx =
                        (self.thread_view.find_match_idx + len - 1) % len;
                    self.thread_view.scroll =
                        self.thread_view.find_match_lines[self.thread_view.find_match_idx];
                } else {
                    self.handle_rsvp(&focused_parsed, RsvpStatus::Declined);
                }
            }
            KeyCode::Char('p') => {
                if !self.thread_view.find_query.is_empty()
                    && !self.thread_view.find_match_lines.is_empty()
                {
                    let len = self.thread_view.find_match_lines.len();
                    self.thread_view.find_match_idx =
                        (self.thread_view.find_match_idx + len - 1) % len;
                    self.thread_view.scroll =
                        self.thread_view.find_match_lines[self.thread_view.find_match_idx];
                } else if self.thread_view.focused_msg > 0 {
                    self.thread_view
                        .jump_to_message(self.thread_view.focused_msg - 1);
                }
            }
            KeyCode::Enter => {
                self.thread_view.toggle_focused_message();
                self.spawn_inline_images_for_current_thread();
            }
            KeyCode::Char('E') => {
                self.thread_view.toggle_all_messages(msg_count);
                self.spawn_inline_images_for_current_thread();
            }
            KeyCode::Char('Z') => self.thread_view.toggle_focused_quote(),
            KeyCode::Char('l') | KeyCode::Right => {
                if self.thread_view.has_wide_table {
                    self.thread_view.table_pan = self.thread_view.table_pan.saturating_add(6);
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.thread_view.table_pan = self.thread_view.table_pan.saturating_sub(6);
            }
            KeyCode::Char('[') => {
                self.state.reading_width = self.state.reading_width.saturating_sub(4).max(52);
                self.save_state();
            }
            KeyCode::Char(']') => {
                self.state.reading_width = (self.state.reading_width + 4).min(160);
                self.save_state();
            }
            KeyCode::Char('q') => {
                self.ai_chord_pending = true;
            }
            KeyCode::Char('r') => {
                // If focused message has a Docs comment card with comment_id, reply to Docs comment
                if let Some(ref parsed) = focused_parsed {
                    if let Some(ref doc) = parsed.docs {
                        if !doc.is_share_notification {
                            if let Some(ref cid) = doc.comment_id {
                                if self.config.enable_drive {
                                    self.docs_reply.open_for(
                                        doc.file_id.clone(),
                                        cid.clone(),
                                        doc.doc_title.clone(),
                                    );
                                } else {
                                    self.footer.toast = Some(Toast::warning(
                                        "Drive API disabled — enable with --drive or press O to open in browser",
                                    ));
                                }
                                return;
                            }
                        }
                    }
                }
                if let (Some(t), Some(m)) = (&thread, &focused_msg) {
                    self.composer.open_reply(
                        &t.id,
                        m,
                        false,
                        self.cache.data.profile_email.as_deref(),
                    );
                }
            }
            KeyCode::Char('a') => {
                if let (Some(t), Some(m)) = (&thread, &focused_msg) {
                    self.composer.open_reply(
                        &t.id,
                        m,
                        true,
                        self.cache.data.profile_email.as_deref(),
                    );
                }
            }
            KeyCode::Char('f') => {
                if let Some(ref m) = focused_msg {
                    self.composer.open_forward(m);
                }
            }
            KeyCode::Char('e') => {
                if let (Some(t), Some(m)) = (&thread, &focused_msg) {
                    if m.is_draft() {
                        self.composer.open_edit_draft(&t.id, m, None);
                    }
                }
            }
            KeyCode::Char('v') => {
                if let (Some(t), Some(m)) = (&thread, &focused_msg) {
                    if m.is_draft() {
                        self.clear_kitty_thread_images();
                        self.composer.open_edit_draft(&t.id, m, None);
                        let editor = self.config.effective_editor();
                        match self.composer.edit_in_external_editor(Some(&editor)) {
                            Ok(()) => {
                                self.needs_full_redraw = true;
                                self.footer.toast = Some(Toast::info("Reloaded draft from editor"));
                            }
                            Err(err) => {
                                self.needs_full_redraw = true;
                                self.footer.toast =
                                    Some(Toast::error(format!("Editor error: {err}")));
                            }
                        }
                    }
                }
            }
            KeyCode::Char('S') => {
                if let Some(ref m) = focused_msg {
                    if m.is_draft() {
                        self.spawn_send_draft(
                            m.id.clone(),
                            Some(self.thread_view.thread_id.clone()),
                        );
                    }
                }
            }
            KeyCode::Char('D') => {
                if let Some(ref m) = focused_msg {
                    if m.is_draft() {
                        self.spawn_delete_draft(
                            m.id.clone(),
                            Some(self.thread_view.thread_id.clone()),
                        );
                        return;
                    }
                }
                if let Some(ref parsed) = focused_parsed {
                    if let Some(ref doc) = parsed.docs {
                        if let Some(ref cid) = doc.comment_id {
                            if self.config.enable_drive {
                                self.spawn_drive_resolve(doc.file_id.clone(), cid.clone());
                            } else {
                                self.footer.toast = Some(Toast::warning(
                                    "Drive API disabled — enable with --drive or press O to open in browser",
                                ));
                            }
                        }
                    }
                }
            }
            KeyCode::Char('Y') => self.handle_rsvp(&focused_parsed, RsvpStatus::Accepted),
            KeyCode::Char('M') => self.handle_rsvp(&focused_parsed, RsvpStatus::Tentative),
            KeyCode::Char('K') => self.handle_open_invite_in_cal_dash(&focused_parsed),
            KeyCode::Char('i') => {
                if let (Some(m), Some(parsed)) = (&focused_msg, &focused_parsed) {
                    if let Some(att) = parsed.attachments.first() {
                        self.spawn_load_attachment(m.id.clone(), att.clone());
                    } else {
                        self.footer.toast = Some(Toast::info("No attachments on focused message"));
                    }
                }
            }
            KeyCode::Char('A') => {
                let tid = self.thread_view.thread_id.clone();
                self.apply_archive(vec![tid]);
                self.return_to_inbox();
            }
            KeyCode::Char('#') => {
                let tid = self.thread_view.thread_id.clone();
                self.apply_trash(vec![tid]);
                self.return_to_inbox();
            }
            KeyCode::Char('*') => {
                if let Some(ref t) = thread {
                    self.apply_star(vec![t.id.clone()], !t.is_starred());
                }
            }
            KeyCode::Char('c') => {
                if let Some(ref t) = thread {
                    self.move_category.open_for_threads(vec![t.id.clone()]);
                }
            }
            KeyCode::Char('C') => {
                if let Some(ref t) = thread {
                    self.label_picker.open_for_threads(
                        vec![t.id.clone()],
                        &t.all_label_ids(),
                        &self.cache.data.labels,
                    );
                }
            }
            KeyCode::Char('m') => {
                let tid = self.thread_view.thread_id.clone();
                self.apply_mark_read(vec![tid], false);
                self.return_to_inbox();
            }
            KeyCode::Char('U') => self.apply_undo(),
            KeyCode::Char('O') => {
                if let Some(ref t) = thread {
                    let links = collect_thread_links(t, &self.parsed_cache);
                    self.link_picker.open_with_links(links);
                }
            }
            KeyCode::Char('y') => {
                if let Some(ref m) = focused_msg {
                    let _ = copy_to_clipboard(&m.id);
                    self.footer.toast =
                        Some(Toast::success(format!("Copied message ID: {}", m.id)));
                }
            }
            KeyCode::Char('R') => {
                if self.offline {
                    self.footer.toast = Some(Toast::info("Offline mode — sync disabled"));
                } else {
                    self.spawn_fetch_thread(self.thread_view.thread_id.clone());
                    self.footer.toast = Some(Toast::info("Refreshing thread..."));
                }
            }
            _ => {}
        }
    }

    fn open_link_in_browser(&mut self, url: &str) {
        match open_url(url, self.config.open_command.as_deref()) {
            OpenUrlStatus::Opened { command } => {
                self.footer.toast = Some(Toast::info(format!("Opened link via {command}")));
            }
            OpenUrlStatus::Fallback { url, .. } => {
                let _ = copy_to_clipboard(&url);
                self.footer.toast = Some(Toast::warning(format!(
                    "No browser opener; copied URL: {url}"
                )));
            }
        }
    }

    fn dispatch_cross_dash_url(&mut self, url: &str, new_tab: bool) {
        let target = classify_cross_dash_url(url);
        if let Some((bin_name, tab_title, args)) =
            build_target_args(&target, self.paths.account.as_deref())
        {
            if self.launch_sibling_dash(bin_name, tab_title, &args, new_tab) {
                return;
            }
        }
        self.open_link_in_browser(url);
    }

    fn launch_sibling_dash(
        &mut self,
        bin_name: &str,
        tab_title: &str,
        args: &[String],
        new_tab: bool,
    ) -> bool {
        let Some(bin) = resolve_sibling_binary(bin_name) else {
            return false;
        };

        if new_tab && spawn_in_kmux_tab(tab_title, &bin, args) {
            self.footer.toast = Some(Toast::success(format!(
                "Opened in new kmux tab ({bin_name})"
            )));
            return true;
        }

        // In-place handoff: cleanly suspend gmail-dash TUI, run sibling dash, then restore.
        self.clear_kitty_thread_images();
        {
            let mut stdout = io::stdout();
            let _ = delete_kitty_images(&mut stdout);
            let _ = restore_terminal();
        }

        let status_res = std::process::Command::new(&bin).args(args).status();

        let _ = enter_terminal();
        self.init_terminal_pin();
        self.publish_badges(true);
        self.needs_full_redraw = true;

        match status_res {
            Ok(st) if st.success() => {
                self.footer.toast = Some(Toast::info(format!("Returned from {bin_name}")));
                true
            }
            Ok(st) => {
                self.footer.toast = Some(Toast::warning(format!(
                    "{bin_name} exited with status {st}"
                )));
                true
            }
            Err(err) => {
                self.footer.toast = Some(Toast::error(format!(
                    "Failed to launch {} ({err})",
                    bin.display()
                )));
                false
            }
        }
    }

    fn open_in_cal_dash(
        &mut self,
        event_arg: Option<&str>,
        date_opt: Option<&str>,
        new_tab: bool,
    ) -> bool {
        let mut args: Vec<String> = Vec::new();
        if let Some(ref acct) = self.paths.account {
            args.push("--account".to_string());
            args.push(acct.clone());
        }
        if let Some(ev) = event_arg.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--event".to_string());
            args.push(ev.to_string());
        }
        if let Some(d) = date_opt.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--date".to_string());
            args.push(d.to_string());
        }
        self.launch_sibling_dash("cal-dash", "cal-dash", &args, new_tab)
    }

    fn handle_open_invite_in_cal_dash(&mut self, focused_parsed: &Option<ParsedMsgCache>) {
        let Some(ev) = focused_parsed.as_ref().and_then(|p| p.ics.as_ref()) else {
            return;
        };
        let event_arg = if !ev.uid.trim().is_empty() {
            Some(ev.uid.as_str())
        } else if let Some(ref id) = ev.decoded_event_id {
            Some(id.as_str())
        } else {
            ev.calendar_url.as_deref()
        };
        let date_str = ev.start.map(|dt| dt.format("%Y-%m-%d").to_string());

        if !self.open_in_cal_dash(event_arg, date_str.as_deref(), false) {
            if let Some(ref url) = ev.calendar_url {
                self.open_link_in_browser(url);
            } else {
                self.footer.toast = Some(Toast::warning(
                    "cal-dash binary not found — install cal-dash to open calendar invites",
                ));
            }
        }
    }

    fn handle_rsvp(&mut self, focused_parsed: &Option<ParsedMsgCache>, status: RsvpStatus) {
        let Some(ev) = focused_parsed.as_ref().and_then(|p| p.ics.as_ref()) else {
            return;
        };
        if !self.config.enable_calendar {
            self.footer.toast = Some(Toast::warning(
                "Calendar RSVP disabled — run `gmail-dash --login --calendar` to enable",
            ));
            return;
        }
        let Some(cal) = self.calendar.clone() else {
            self.footer.toast = Some(Toast::warning("Not authenticated for Calendar RSVP"));
            return;
        };
        let uid = ev.uid.clone();
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match cal.respond_to_invite(&uid, status).await {
                Ok(crate::calendar::CalendarRsvpResult::Updated(_)) => {
                    let _ = tx.send(AppEvent::CalendarRsvpDone {
                        message: format!("RSVP updated: {}", status.as_api_str()),
                        is_warning: false,
                    });
                }
                Ok(crate::calendar::CalendarRsvpResult::Disabled) => {
                    let _ = tx.send(AppEvent::CalendarRsvpDone {
                        message: "Calendar scope not granted — re-run --login --calendar"
                            .to_string(),
                        is_warning: true,
                    });
                }
                Ok(crate::calendar::CalendarRsvpResult::EventNotFound) => {
                    let _ = tx.send(AppEvent::CalendarRsvpDone {
                        message: "Event not found on primary calendar".to_string(),
                        is_warning: true,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!("RSVP failed: {err}")));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn check_category_dwell(&mut self) {
        if self.category_dwell_recorded || self.screen != Screen::Inbox {
            return;
        }
        if let Some((ref tab_name, started)) = self.category_dwell_started {
            if started.elapsed() >= CATEGORY_SEEN_DWELL_DURATION {
                let name = tab_name.clone();
                self.category_dwell_recorded = true;
                if self
                    .state
                    .mark_category_seen(&name, chrono::Utc::now().timestamp())
                {
                    self.save_state();
                }
            }
        }
    }

    fn switch_tab(&mut self, idx: usize) {
        self.state.active_tab = idx;
        self.inbox.server_search_query = None;
        self.inbox.cursor = 0;
        self.inbox.scroll = 0;
        self.inbox.selected_threads.clear();
        self.save_state();

        // Start dwell timer for category tabs so visiting them for >= 1.5s clears their teaser
        self.category_dwell_recorded = false;
        let tab_name = self.active_tab_name().to_string();
        if ["Updates", "Forums", "Social", "Promotions"]
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&tab_name))
        {
            self.category_dwell_started = Some((tab_name, Instant::now()));
        } else {
            self.category_dwell_started = None;
        }

        if !self.offline {
            if let Some(tab) = self.config.tabs.get(idx).cloned() {
                if !self.cache.data.tab_thread_ids.contains_key(&tab.name) {
                    let (query, labels) = tab.api_filter();
                    let query_owned = query.map(ToOwned::to_owned);
                    let labels_owned: Vec<String> =
                        labels.into_iter().map(ToOwned::to_owned).collect();
                    self.spawn_sync_tab(
                        tab.name,
                        query_owned,
                        labels_owned,
                        35,
                        None,
                        false,
                        false,
                    );
                }
            }
        }
    }

    fn step_adjacent_thread(&mut self, delta: isize) {
        let items = self.visible_inbox_items();
        let thread_ids: Vec<String> = items
            .into_iter()
            .filter_map(|i| match i {
                InboxItem::Thread(id) => Some(id),
                _ => None,
            })
            .collect();
        if let Some(pos) = thread_ids
            .iter()
            .position(|id| id == &self.thread_view.thread_id)
        {
            let next_pos = pos as isize + delta;
            if next_pos >= 0 && (next_pos as usize) < thread_ids.len() {
                let next_id = &thread_ids[next_pos as usize];
                if let Some(t) = self.cache.data.threads.get(next_id).cloned() {
                    self.open_thread_screen(&t);
                }
            }
        }
    }

    fn target_inbox_thread_ids(&self, items: &[InboxItem]) -> Vec<String> {
        if !self.inbox.selected_threads.is_empty() {
            return self.inbox.selected_threads.iter().cloned().collect();
        }
        if let Some(InboxItem::Thread(tid)) = items.get(self.inbox.cursor) {
            return vec![tid.clone()];
        }
        Vec::new()
    }

    // -----------------------------------------------------------------------
    // Actions & Undo
    // -----------------------------------------------------------------------

    fn apply_archive(&mut self, ids: Vec<String>) {
        self.undo_stack.push(UndoAction::Archive(ids.clone()));
        self.inbox.selected_threads.clear();
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot archive"));
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut updated = Vec::new();
            let mut failed = None;
            for id in &ids {
                match gmail.archive_thread(id).await {
                    Ok(t) => updated.push(t),
                    Err(e) => failed = Some(e.to_string()),
                }
            }
            if let Some(err) = failed {
                let _ = tx.send(AppEvent::ActionFailed(format!("Archive failed: {err}")));
            } else {
                let _ = tx.send(AppEvent::ActionSucceeded {
                    toast: format!("Archived {} thread(s) (U to undo)", ids.len()),
                    updated_threads: updated,
                    removed_ids: ids,
                });
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn apply_trash(&mut self, ids: Vec<String>) {
        self.undo_stack.push(UndoAction::Trash(ids.clone()));
        self.inbox.selected_threads.clear();
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot trash"));
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut updated = Vec::new();
            let mut failed = None;
            for id in &ids {
                match gmail.trash_thread(id).await {
                    Ok(t) => updated.push(t),
                    Err(e) => failed = Some(e.to_string()),
                }
            }
            if let Some(err) = failed {
                let _ = tx.send(AppEvent::ActionFailed(format!("Trash failed: {err}")));
            } else {
                let _ = tx.send(AppEvent::ActionSucceeded {
                    toast: format!("Moved {} thread(s) to Trash (U to undo)", ids.len()),
                    updated_threads: updated,
                    removed_ids: ids,
                });
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn apply_star(&mut self, ids: Vec<String>, star: bool) {
        self.inbox.selected_threads.clear();
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut updated = Vec::new();
            for id in &ids {
                let res = if star {
                    gmail.star_thread(id).await
                } else {
                    gmail.unstar_thread(id).await
                };
                if let Ok(t) = res {
                    updated.push(t);
                }
            }
            let _ = tx.send(AppEvent::ActionSucceeded {
                toast: if star {
                    format!("Starred {} thread(s)", ids.len())
                } else {
                    format!("Unstarred {} thread(s)", ids.len())
                },
                updated_threads: updated,
                removed_ids: Vec::new(),
            });
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn apply_mark_read(&mut self, ids: Vec<String>, mark_read: bool) {
        self.undo_stack.push(if mark_read {
            UndoAction::MarkRead(ids.clone())
        } else {
            UndoAction::MarkUnread(ids.clone())
        });
        self.inbox.selected_threads.clear();

        // Optimistic local update
        for id in &ids {
            if let Some(t) = self.cache.data.threads.get_mut(id) {
                for m in &mut t.messages {
                    if mark_read {
                        m.label_ids.retain(|l| l != "UNREAD");
                    } else if !m.label_ids.iter().any(|l| l == "UNREAD") {
                        m.label_ids.push("UNREAD".to_string());
                    }
                }
            }
        }
        self.publish_badges(false);

        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut updated = Vec::new();
            for id in &ids {
                let res = if mark_read {
                    gmail.mark_read(id).await
                } else {
                    gmail.mark_unread(id).await
                };
                if let Ok(t) = res {
                    updated.push(t);
                }
            }
            let _ = tx.send(AppEvent::ActionSucceeded {
                toast: if mark_read {
                    "Marked as read (U to undo)".to_string()
                } else {
                    "Marked as unread (U to undo)".to_string()
                },
                updated_threads: updated,
                removed_ids: Vec::new(),
            });
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn apply_undo(&mut self) {
        let Some(action) = self.undo_stack.pop() else {
            self.footer.toast = Some(Toast::info("Nothing to undo"));
            return;
        };
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot undo"));
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut updated = Vec::new();
            let toast = match action {
                UndoAction::Archive(ids) => {
                    for id in &ids {
                        if let Ok(t) = gmail.unarchive_thread(id).await {
                            updated.push(t);
                        }
                    }
                    format!("Undid archive for {} thread(s)", ids.len())
                }
                UndoAction::Trash(ids) => {
                    for id in &ids {
                        if let Ok(t) = gmail.untrash_thread(id).await {
                            updated.push(t);
                        }
                    }
                    format!("Restored {} thread(s) from Trash", ids.len())
                }
                UndoAction::MarkRead(ids) => {
                    for id in &ids {
                        if let Ok(t) = gmail.mark_unread(id).await {
                            updated.push(t);
                        }
                    }
                    "Undid mark read".to_string()
                }
                UndoAction::MarkUnread(ids) => {
                    for id in &ids {
                        if let Ok(t) = gmail.mark_read(id).await {
                            updated.push(t);
                        }
                    }
                    "Undid mark unread".to_string()
                }
            };
            let _ = tx.send(AppEvent::ActionSucceeded {
                toast,
                updated_threads: updated,
                removed_ids: Vec::new(),
            });
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn action_composer_send(&mut self) {
        let outgoing = self
            .composer
            .build_outgoing(self.cache.data.profile_email.clone());
        if outgoing.to.is_empty() && outgoing.cc.is_empty() && outgoing.bcc.is_empty() {
            self.footer.toast = Some(Toast::warning("Add at least one recipient in To:"));
            return;
        }
        let raw = build_gmail_raw(&outgoing);
        let thread_id = self.composer.thread_id.clone();
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot send"));
            return;
        };
        self.composer.close();
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match gmail.send_message(&raw, thread_id.as_deref()).await {
                Ok(_) => {
                    let _ = tx.send(AppEvent::MessageSent {
                        thread_id,
                        toast: "Message sent".to_string(),
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!("Send failed: {err}")));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn action_composer_save_draft(&mut self) {
        let outgoing = self
            .composer
            .build_outgoing(self.cache.data.profile_email.clone());
        let raw = build_gmail_raw(&outgoing);
        let thread_id = self.composer.thread_id.clone();
        let existing_draft_id = self.composer.draft_id.clone();
        let draft_message_id = self.composer.draft_message_id.clone();
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot save draft"));
            return;
        };
        self.composer.dirty = false;
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let resolved_draft_id = match existing_draft_id {
                Some(did) => Some(did),
                None => match draft_message_id {
                    Some(mid) => gmail.find_draft_id_by_message_id(&mid).await.ok().flatten(),
                    None => None,
                },
            };
            let res = match resolved_draft_id {
                Some(did) => gmail.update_draft(&did, &raw, thread_id.as_deref()).await,
                None => gmail.create_draft(&raw, thread_id.as_deref()).await,
            };
            match res {
                Ok(draft) => {
                    let _ = tx.send(AppEvent::DraftSaved {
                        draft: Box::new(draft),
                        toast: "Draft saved to Gmail".to_string(),
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!("Save draft failed: {err}")));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    // -----------------------------------------------------------------------
    // Background Workers
    // -----------------------------------------------------------------------

    fn spawn_initial_sync(&mut self) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let has_scope = gmail
                .token_manager()
                .has_scope(SCOPE_GMAIL_SETTINGS_BASIC)
                .await;
            let _ = tx.send(AppEvent::FilterScopeChecked(has_scope));
            if let Ok(profile) = gmail.get_profile().await {
                let _ = tx.send(AppEvent::ProfileLoaded(profile));
            }
            if let Ok(labels) = gmail.list_labels().await {
                let _ = tx.send(AppEvent::LabelsLoaded(labels));
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });

        if let Some(people) = self.people.clone() {
            let tx = self.event_tx.clone();
            tokio::spawn(async move {
                if let Ok(contacts) = people.fetch_contacts().await {
                    if !contacts.is_empty() {
                        let _ = tx.send(AppEvent::ContactsLoaded(contacts));
                    }
                }
            });
        }

        self.spawn_incremental_or_full_sync();
    }

    fn spawn_incremental_or_full_sync(&mut self) {
        if let Some(history_id) = self.cache.data.history_id.clone() {
            if !self.cache.data.threads.is_empty() {
                self.spawn_history_sync(history_id);
                return;
            }
        }
        self.spawn_full_sync();
    }

    fn spawn_history_sync(&mut self, start_history_id: String) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        self.last_sync_at = Some(Instant::now());
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match gmail.list_history_all(&start_history_id).await {
                Ok(HistorySyncResult::Expired) => {
                    let _ = tx.send(AppEvent::HistoryExpired);
                }
                Ok(HistorySyncResult::Updated(resp)) => {
                    let (changed_tids, deleted_tids) = resp.collect_thread_changes();
                    let mut updated_threads = Vec::new();
                    let mut still_deleted = Vec::new();
                    for tid in &changed_tids {
                        if let Ok(t) = gmail.get_thread(tid, ThreadFormat::Full).await {
                            updated_threads.push(t);
                        }
                    }
                    for tid in deleted_tids {
                        if !changed_tids.iter().any(|c| c == &tid) {
                            match gmail.get_thread(&tid, ThreadFormat::Full).await {
                                Ok(t) => updated_threads.push(t),
                                Err(_) => still_deleted.push(tid),
                            }
                        }
                    }
                    let _ = tx.send(AppEvent::HistorySynced {
                        updated_threads,
                        deleted_thread_ids: still_deleted,
                        new_history_id: resp.history_id,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!("Sync failed: {err}")));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_full_sync(&mut self) {
        self.last_sync_at = Some(Instant::now());
        // Refresh profile (keeps history_id current on manual `R` sync)
        if let Some(gmail) = self.gmail.clone() {
            let tx = self.event_tx.clone();
            self.pending_syncs += 1;
            tokio::spawn(async move {
                if let Ok(profile) = gmail.get_profile().await {
                    let _ = tx.send(AppEvent::ProfileLoaded(profile));
                }
                let _ = tx.send(AppEvent::SyncTaskDone);
            });
        }

        // Force-refresh the active tab (page 1, Full hydration)
        let mut active_name = String::new();
        if let Some(active) = self.config.tabs.get(self.state.active_tab).cloned() {
            active_name = active.name.clone();
            let (query, labels) = active.api_filter();
            let query_owned = query.map(ToOwned::to_owned);
            let labels_owned: Vec<String> = labels.into_iter().map(ToOwned::to_owned).collect();
            self.spawn_sync_tab(
                active.name,
                query_owned,
                labels_owned,
                35,
                None,
                false,
                false,
            );
        }

        // Refresh un-dismissed category teaser tabs even if already in cache (unchanged threads skipped)
        if active_name.eq_ignore_ascii_case("Primary") {
            for name in ["Updates", "Forums", "Social", "Promotions"] {
                let teaser_id = format!("teaser:{}", name.to_ascii_lowercase());
                if self.state.is_teaser_dismissed(&teaser_id) {
                    continue;
                }
                if let Some(tab) = self
                    .config
                    .tabs
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(name))
                    .cloned()
                {
                    let (query, labels) = tab.api_filter();
                    let query_owned = query.map(ToOwned::to_owned);
                    let labels_owned: Vec<String> =
                        labels.into_iter().map(ToOwned::to_owned).collect();
                    self.spawn_sync_tab(
                        tab.name,
                        query_owned,
                        labels_owned,
                        10,
                        None,
                        false,
                        false,
                    );
                }
            }
        }
    }

    fn maybe_load_older_threads(&mut self, visible_len: usize) {
        if self.offline || visible_len == 0 {
            return;
        }
        if self.inbox.cursor + 5 >= visible_len {
            self.spawn_load_older_threads();
        }
    }

    fn spawn_load_older_threads(&mut self) {
        if self.offline {
            return;
        }
        let (tab_name, query, label_ids, is_search) =
            if let Some(ref sq) = self.inbox.server_search_query {
                ("__search__".to_string(), Some(sq.clone()), Vec::new(), true)
            } else if let Some(tab) = self.config.tabs.get(self.state.active_tab).cloned() {
                let (q, labels) = tab.api_filter();
                let q_owned = q.map(ToOwned::to_owned);
                let labels_owned: Vec<String> = labels.into_iter().map(ToOwned::to_owned).collect();
                (tab.name, q_owned, labels_owned, false)
            } else {
                return;
            };

        let Some(Some(page_token)) = self.tab_next_page_tokens.get(&tab_name).cloned() else {
            return;
        };
        if self.loading_more_tabs.contains(&tab_name) || self.syncing_tabs.contains(&tab_name) {
            return;
        }
        self.spawn_sync_tab(
            tab_name,
            query,
            label_ids,
            35,
            Some(page_token),
            true,
            is_search,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_sync_tab(
        &mut self,
        tab_name: String,
        query: Option<String>,
        label_ids: Vec<String>,
        max_results: u32,
        page_token: Option<String>,
        append: bool,
        is_search: bool,
    ) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        // Deduplicate in-flight syncs for the same tab
        if append {
            if !self.loading_more_tabs.insert(tab_name.clone()) {
                return;
            }
        } else if !is_search && !self.syncing_tabs.insert(tab_name.clone()) {
            return;
        }

        // Page 1 fetches Full bodies eagerly; paginated older pages fetch Metadata first and
        // lazy-hydrate Full bodies on open.
        let format = if append {
            ThreadFormat::Metadata
        } else {
            ThreadFormat::Full
        };

        // Snapshot cached thread history IDs so unchanged threads skip `threads.get`
        let known_history: HashMap<String, Option<String>> = self
            .cache
            .data
            .threads
            .iter()
            .filter(|(_, t)| {
                if append {
                    !t.is_minimal_skeleton()
                } else {
                    t.has_full_bodies()
                }
            })
            .map(|(id, t)| (id.clone(), t.history_id.clone()))
            .collect();

        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let label_refs: Vec<&str> = label_ids.iter().map(String::as_str).collect();
            match gmail
                .list_threads_with_labels(
                    query.as_deref(),
                    &label_refs,
                    max_results,
                    page_token.as_deref(),
                )
                .await
            {
                Ok(list) => {
                    let thread_ids: Vec<String> =
                        list.threads.iter().map(|s| s.id.clone()).collect();
                    let next_page_token = list.next_page_token;
                    let mut handles = Vec::new();
                    for stub in list.threads {
                        if stub.history_id.is_some()
                            && known_history.get(&stub.id) == Some(&stub.history_id)
                        {
                            continue;
                        }
                        let client = gmail.clone();
                        handles.push(tokio::spawn(async move {
                            client.get_thread(&stub.id, format).await.ok()
                        }));
                    }
                    let mut threads = Vec::new();
                    for h in handles {
                        if let Ok(Some(t)) = h.await {
                            threads.push(t);
                        }
                    }
                    let _ = tx.send(AppEvent::TabThreadsLoaded {
                        tab_name,
                        thread_ids,
                        threads,
                        next_page_token,
                        append,
                        is_search,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::TabSyncFailed {
                        tab_name: tab_name.clone(),
                        message: format!("Failed to sync {tab_name}: {err}"),
                    });
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_search_threads(&mut self, query: String) {
        self.spawn_sync_tab(
            "__search__".to_string(),
            Some(query),
            Vec::new(),
            35,
            None,
            false,
            true,
        );
    }

    fn spawn_fetch_thread(&mut self, thread_id: String) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match gmail.get_thread(&thread_id, ThreadFormat::Full).await {
                Ok(t) => {
                    let _ = tx.send(AppEvent::ThreadLoaded(t));
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!(
                        "Failed to load thread: {err}"
                    )));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_move_category(
        &mut self,
        thread_ids: Vec<String>,
        target_name: String,
        target_label: String,
    ) {
        self.inbox.selected_threads.clear();
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot move category"));
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut updated = Vec::new();
            let mut failed = None;
            for id in &thread_ids {
                match gmail.move_thread_to_category(id, &target_label).await {
                    Ok(()) => {
                        if let Ok(t) = gmail.get_thread(id, ThreadFormat::Full).await {
                            updated.push(t);
                        }
                    }
                    Err(e) => failed = Some(e.to_string()),
                }
            }
            if let Some(err) = failed {
                let _ = tx.send(AppEvent::ActionFailed(format!(
                    "Move category failed: {err}"
                )));
            } else {
                let _ = tx.send(AppEvent::ActionSucceeded {
                    toast: format!("Moved {} thread(s) to {target_name}", thread_ids.len()),
                    updated_threads: updated,
                    removed_ids: Vec::new(),
                });
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_count_filter_matches(&mut self, query: String) {
        let Some(gmail) = self.gmail.clone() else {
            self.create_filter.counting = false;
            return;
        };
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            if let Ok((count, thread_ids)) = gmail.count_matching_inbox_threads(&query, 100).await {
                let _ = tx.send(AppEvent::FilterMatchCount {
                    query,
                    count,
                    thread_ids,
                });
            }
        });
    }

    fn spawn_create_filter_and_move(
        &mut self,
        thread_ids: Vec<String>,
        target_name: String,
        target_label: String,
        query: String,
        apply_existing: bool,
        matching_thread_ids: Vec<String>,
    ) {
        self.inbox.selected_threads.clear();
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot create filter"));
            return;
        };
        let has_scope = self.has_filter_scope;
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let mut all_ids = thread_ids;
            if apply_existing {
                for id in matching_thread_ids {
                    if !all_ids.contains(&id) {
                        all_ids.push(id);
                    }
                }
            }

            let filter_created = if has_scope {
                let req = build_category_filter_request(&query, &target_label);
                match gmail.create_filter(&req).await {
                    Ok(_) => Ok(true),
                    Err(err) => Err(err.to_string()),
                }
            } else {
                Ok(false)
            };

            let mut updated = Vec::new();
            for id in &all_ids {
                if gmail
                    .move_thread_to_category(id, &target_label)
                    .await
                    .is_ok()
                {
                    if let Ok(t) = gmail.get_thread(id, ThreadFormat::Full).await {
                        updated.push(t);
                    }
                }
            }

            match filter_created {
                Ok(true) => {
                    let _ = tx.send(AppEvent::ActionSucceeded {
                        toast: format!(
                            "Created filter → {target_name} & moved {} thread(s)",
                            all_ids.len()
                        ),
                        updated_threads: updated,
                        removed_ids: Vec::new(),
                    });
                }
                Ok(false) => {
                    let _ = tx.send(AppEvent::ActionSucceeded {
                        toast: format!(
                            "Moved {} thread(s) to {target_name} (press L + A-4 Filters to save persistent filter)",
                            all_ids.len()
                        ),
                        updated_threads: updated,
                        removed_ids: Vec::new(),
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!(
                        "Moved threads, but filter creation failed: {err}"
                    )));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_modify_labels(
        &mut self,
        thread_ids: Vec<String>,
        add: Vec<String>,
        remove: Vec<String>,
    ) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            let add_refs: Vec<&str> = add.iter().map(String::as_str).collect();
            let rem_refs: Vec<&str> = remove.iter().map(String::as_str).collect();
            let mut updated = Vec::new();
            for id in &thread_ids {
                if let Ok(t) = gmail.modify_thread_labels(id, &add_refs, &rem_refs).await {
                    updated.push(t);
                }
            }
            let _ = tx.send(AppEvent::ActionSucceeded {
                toast: format!("Updated labels for {} thread(s)", thread_ids.len()),
                updated_threads: updated,
                removed_ids: Vec::new(),
            });
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_send_draft(&mut self, draft_message_id: String, thread_id: Option<String>) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match gmail.find_draft_id_by_message_id(&draft_message_id).await {
                Ok(Some(draft_id)) => match gmail.send_draft(&draft_id).await {
                    Ok(_) => {
                        let _ = tx.send(AppEvent::MessageSent {
                            thread_id,
                            toast: "Draft sent".to_string(),
                        });
                    }
                    Err(err) => {
                        let _ =
                            tx.send(AppEvent::ActionFailed(format!("Send draft failed: {err}")));
                    }
                },
                Ok(None) => {
                    let _ = tx.send(AppEvent::ActionFailed(
                        "Could not resolve Gmail draft ID for this message".to_string(),
                    ));
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!(
                        "Failed to look up draft ID: {err}"
                    )));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_delete_draft(&mut self, draft_message_id: String, thread_id: Option<String>) {
        let Some(gmail) = self.gmail.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match gmail.find_draft_id_by_message_id(&draft_message_id).await {
                Ok(Some(draft_id)) => match gmail.delete_draft(&draft_id).await {
                    Ok(()) => {
                        let _ = tx.send(AppEvent::DraftDeleted {
                            thread_id,
                            toast: "Draft discarded".to_string(),
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(AppEvent::ActionFailed(format!(
                            "Discard draft failed: {err}"
                        )));
                    }
                },
                Ok(None) => {
                    let _ = tx.send(AppEvent::ActionFailed(
                        "Could not resolve Gmail draft ID for this message".to_string(),
                    ));
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!(
                        "Failed to look up draft ID: {err}"
                    )));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_drive_reply(&mut self, file_id: String, comment_id: String, content: String) {
        let Some(drive) = self.drive.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match drive
                .reply_to_comment(&file_id, &comment_id, &content)
                .await
            {
                Ok(DriveActionResult::Replied { .. }) => {
                    let _ = tx.send(AppEvent::DriveActionDone {
                        message: "Posted reply to Google Docs comment".to_string(),
                        is_warning: false,
                    });
                }
                Ok(DriveActionResult::Disabled) => {
                    let _ = tx.send(AppEvent::DriveActionDone {
                        message: "Drive scope not granted — re-run --login --drive".to_string(),
                        is_warning: true,
                    });
                }
                Ok(_) => {}
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!("Drive reply failed: {err}")));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_drive_resolve(&mut self, file_id: String, comment_id: String) {
        let Some(drive) = self.drive.clone() else {
            return;
        };
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        tokio::spawn(async move {
            match drive.resolve_comment(&file_id, &comment_id, None).await {
                Ok(DriveActionResult::Resolved { .. }) => {
                    let _ = tx.send(AppEvent::DriveActionDone {
                        message: "Resolved Google Docs comment".to_string(),
                        is_warning: false,
                    });
                }
                Ok(DriveActionResult::Disabled) => {
                    let _ = tx.send(AppEvent::DriveActionDone {
                        message: "Drive scope not granted — re-run --login --drive".to_string(),
                        is_warning: true,
                    });
                }
                Ok(_) => {}
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!(
                        "Drive resolve failed: {err}"
                    )));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    fn spawn_load_attachment(&mut self, message_id: String, att: crate::gmail::AttachmentMeta) {
        if let Some(inline) = att.inline_data {
            if let Ok(path) = self
                .cache
                .save_attachment(&message_id, &att.filename, &inline)
            {
                self.image_preview
                    .open_attachment(att.filename, att.mime_type, path, inline);
            }
            return;
        }
        let cached_path = self.cache.attachment_path(&message_id, &att.filename);
        if cached_path.exists() {
            if let Ok(bytes) = std::fs::read(&cached_path) {
                self.image_preview
                    .open_attachment(att.filename, att.mime_type, cached_path, bytes);
                return;
            }
        }
        let Some(att_id) = att.attachment_id else {
            self.footer.toast = Some(Toast::warning("Attachment has no downloadable payload"));
            return;
        };
        let Some(gmail) = self.gmail.clone() else {
            self.footer.toast = Some(Toast::warning("Offline — cannot download attachment"));
            return;
        };
        let cache = self.cache.clone();
        let tx = self.event_tx.clone();
        self.pending_syncs += 1;
        self.footer.toast = Some(Toast::info(format!("Downloading {}...", att.filename)));
        tokio::spawn(async move {
            match gmail.get_attachment(&message_id, &att_id).await {
                Ok(data) => match cache.save_attachment(&message_id, &att.filename, &data.data) {
                    Ok(path) => {
                        let _ = tx.send(AppEvent::AttachmentReady {
                            filename: att.filename,
                            mime_type: att.mime_type,
                            path,
                            bytes: data.data,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::ActionFailed(format!(
                            "Failed to cache attachment: {e}"
                        )));
                    }
                },
                Err(err) => {
                    let _ = tx.send(AppEvent::ActionFailed(format!(
                        "Attachment download failed: {err}"
                    )));
                }
            }
            let _ = tx.send(AppEvent::SyncTaskDone);
        });
    }

    // -----------------------------------------------------------------------
    // Event Handling
    // -----------------------------------------------------------------------

    fn handle_app_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::ProfileLoaded(profile) => {
                self.cache.data.profile_email = Some(profile.email_address);
                if self.cache.data.history_id.is_none() && !profile.history_id.is_empty() {
                    self.cache.data.history_id = Some(profile.history_id);
                }
            }
            AppEvent::LabelsLoaded(labels) => {
                self.cache.data.labels = labels;
            }
            AppEvent::TabThreadsLoaded {
                tab_name,
                thread_ids,
                threads,
                next_page_token,
                append,
                is_search,
            } => {
                self.contacts.ingest_threads(&threads);
                for t in threads {
                    let msg_ids: Vec<String> = t.messages.iter().map(|m| m.id.clone()).collect();
                    if merge_into_cache(&mut self.cache.data.threads, t) {
                        for mid in msg_ids {
                            self.parsed_cache.remove(&mid);
                        }
                    }
                }
                self.syncing_tabs.remove(&tab_name);
                self.loading_more_tabs.remove(&tab_name);
                self.tab_next_page_tokens
                    .insert(tab_name.clone(), next_page_token);
                if is_search {
                    if append {
                        for id in thread_ids {
                            if !self.inbox.server_search_thread_ids.contains(&id) {
                                self.inbox.server_search_thread_ids.push(id);
                            }
                        }
                    } else {
                        self.inbox.server_search_thread_ids = thread_ids;
                    }
                } else if append {
                    let entry = self.cache.data.tab_thread_ids.entry(tab_name).or_default();
                    for id in thread_ids {
                        if !entry.contains(&id) {
                            entry.push(id);
                        }
                    }
                    sort_thread_ids_by_date(entry, &self.cache.data.threads);
                } else {
                    let mut sorted = thread_ids;
                    sort_thread_ids_by_date(&mut sorted, &self.cache.data.threads);
                    self.cache.data.tab_thread_ids.insert(tab_name, sorted);
                }
                self.publish_badges(false);
                self.save_cache();
            }
            AppEvent::TabSyncFailed { tab_name, message } => {
                self.syncing_tabs.remove(&tab_name);
                self.loading_more_tabs.remove(&tab_name);
                self.footer.toast = Some(Toast::error(message));
            }
            AppEvent::ThreadLoaded(thread) => {
                self.contacts.ingest_threads(std::slice::from_ref(&thread));
                let tid = thread.id.clone();
                let msg_ids: Vec<String> = thread.messages.iter().map(|m| m.id.clone()).collect();
                if merge_into_cache(&mut self.cache.data.threads, thread) {
                    for mid in msg_ids {
                        self.parsed_cache.remove(&mid);
                    }
                }
                if self.screen == Screen::ThreadDetail && self.thread_view.thread_id == tid {
                    if let Some(merged) = self.cache.data.threads.get(&tid).cloned() {
                        if self.thread_view.expanded_msgs.is_empty() {
                            self.thread_view.open_thread(&merged);
                        }
                    }
                    self.ensure_current_thread_parsed();
                    self.spawn_inline_images_for_current_thread();
                }
                self.publish_badges(false);
                self.save_cache();
            }
            AppEvent::HistorySynced {
                updated_threads,
                deleted_thread_ids,
                new_history_id,
            } => {
                if let Some(hid) = new_history_id {
                    self.cache.data.history_id = Some(hid);
                }
                let had_changes = !updated_threads.is_empty() || !deleted_thread_ids.is_empty();
                if !deleted_thread_ids.is_empty() {
                    for tid in &deleted_thread_ids {
                        self.cache.data.threads.remove(tid);
                    }
                    for list in self.cache.data.tab_thread_ids.values_mut() {
                        list.retain(|id| !deleted_thread_ids.contains(id));
                    }
                }
                if !updated_threads.is_empty() {
                    self.contacts.ingest_threads(&updated_threads);
                    for t in updated_threads {
                        let tid = t.id.clone();
                        let msg_ids: Vec<String> =
                            t.messages.iter().map(|m| m.id.clone()).collect();
                        let t_labels = t.all_label_ids();
                        let is_trashed_or_spam =
                            t_labels.iter().any(|l| l == "TRASH" || l == "SPAM");
                        for tab in &self.config.tabs {
                            let Some(ref req_label) = tab.label_id else {
                                continue;
                            };
                            let req_labels: Vec<&str> = if req_label.starts_with("CATEGORY_") {
                                vec!["INBOX", req_label.as_str()]
                            } else {
                                vec![req_label.as_str()]
                            };
                            if let Some(list) = self.cache.data.tab_thread_ids.get_mut(&tab.name) {
                                let matches = !is_trashed_or_spam
                                    && req_labels
                                        .iter()
                                        .all(|req| t_labels.iter().any(|l| l == req));
                                if matches {
                                    if !list.iter().any(|id| id == &tid) {
                                        list.insert(0, tid.clone());
                                    }
                                } else {
                                    list.retain(|id| id != &tid);
                                }
                            }
                        }
                        if merge_into_cache(&mut self.cache.data.threads, t) {
                            for mid in msg_ids {
                                self.parsed_cache.remove(&mid);
                            }
                        }
                    }
                    for list in self.cache.data.tab_thread_ids.values_mut() {
                        sort_thread_ids_by_date(list, &self.cache.data.threads);
                    }
                    self.save_cache();
                }
                // Refresh active query-based tab (e.g. Primary `in:inbox category:primary`) so
                // Gmail's server-side category classification stays exact.
                if had_changes {
                    if let Some(active) = self.config.tabs.get(self.state.active_tab).cloned() {
                        let (query, labels) = active.api_filter();
                        let query_owned = query.map(ToOwned::to_owned);
                        let labels_owned: Vec<String> =
                            labels.into_iter().map(ToOwned::to_owned).collect();
                        if query_owned.is_some() {
                            self.spawn_sync_tab(
                                active.name,
                                query_owned,
                                labels_owned,
                                35,
                                None,
                                false,
                                false,
                            );
                        }
                    }
                }
                self.publish_badges(false);
            }
            AppEvent::HistoryExpired => {
                self.cache.data.history_id = None;
                self.spawn_full_sync();
            }
            AppEvent::ActionSucceeded {
                toast,
                updated_threads,
                removed_ids,
            } => {
                for t in updated_threads {
                    let msg_ids: Vec<String> = t.messages.iter().map(|m| m.id.clone()).collect();
                    if merge_into_cache(&mut self.cache.data.threads, t) {
                        for mid in msg_ids {
                            self.parsed_cache.remove(&mid);
                        }
                    }
                }
                if !removed_ids.is_empty() {
                    for list in self.cache.data.tab_thread_ids.values_mut() {
                        list.retain(|id| !removed_ids.contains(id));
                    }
                }
                self.footer.toast = Some(Toast::success(toast));
                self.publish_badges(false);
                self.save_cache();
            }
            AppEvent::ActionFailed(msg) => {
                self.footer.toast = Some(Toast::error(msg));
            }
            AppEvent::DraftSaved { draft, toast } => {
                self.composer.draft_id = Some(draft.id);
                self.footer.toast = Some(Toast::success(toast));
            }
            AppEvent::DraftDeleted { thread_id, toast } => {
                self.footer.toast = Some(Toast::info(toast));
                if let Some(tid) = thread_id {
                    self.spawn_fetch_thread(tid);
                }
            }
            AppEvent::MessageSent { thread_id, toast } => {
                self.footer.toast = Some(Toast::success(toast));
                if let Some(tid) = thread_id {
                    self.spawn_fetch_thread(tid);
                }
            }
            AppEvent::CalendarRsvpDone {
                message,
                is_warning,
            }
            | AppEvent::DriveActionDone {
                message,
                is_warning,
            } => {
                self.footer.toast = Some(if is_warning {
                    Toast::warning(message)
                } else {
                    Toast::success(message)
                });
            }
            AppEvent::ContactsLoaded(list) => {
                self.contacts.merge(list);
                self.save_cache();
            }
            AppEvent::AttachmentReady {
                filename,
                mime_type,
                path,
                bytes,
            } => {
                self.image_preview
                    .open_attachment(filename, mime_type, path, bytes);
            }
            AppEvent::InlineImageLoaded {
                src,
                png_bytes,
                width_px,
                height_px,
            } => {
                let kitty_id = self.next_kitty_image_id;
                self.next_kitty_image_id = self.next_kitty_image_id.wrapping_add(1).max(1);
                self.inline_images.insert(
                    src,
                    InlineImageState::Loaded {
                        kitty_id,
                        png_bytes: Arc::new(png_bytes),
                        width_px,
                        height_px,
                    },
                );
            }
            AppEvent::InlineImageFailed { src } => {
                self.inline_images.insert(src, InlineImageState::Failed);
            }
            AppEvent::LoginSessionReady {
                auth_url,
                ssh_tunnel_cmd,
                port,
            } => {
                if self.login_modal.open {
                    self.login_modal.session = AuthSessionStatus::Waiting {
                        auth_url,
                        ssh_tunnel_cmd,
                        port,
                    };
                }
            }
            AppEvent::LoginCompleted => {
                self.login_task = None;
                self.login_manual_tx = None;
                match load_token_manager(&self.config, &self.paths) {
                    Ok(tm) => {
                        self.gmail = Some(GmailClient::new(tm.clone()));
                        self.calendar =
                            Some(CalendarClient::new(tm.clone(), self.config.enable_calendar));
                        self.drive = Some(DriveClient::new(tm.clone(), self.config.enable_drive));
                        self.people = Some(PeopleClient::new(tm, self.config.enable_contacts));
                        self.login_modal.close();
                        self.footer.toast = Some(Toast::success("Signed in to Gmail! Syncing..."));
                        self.spawn_initial_sync();
                    }
                    Err(err) => {
                        self.login_modal.error = Some(format!("Token reload failed: {err}"));
                    }
                }
            }
            AppEvent::LoginFailed(err) => {
                self.login_task = None;
                self.login_manual_tx = None;
                if self.login_modal.open {
                    self.login_modal.error = Some(err);
                    // Re-arm a fresh session in Step 2 so user can retry cleanly without closing
                    if self.login_modal.step == LoginStep::Authorize {
                        self.spawn_login_session();
                    }
                } else {
                    self.footer.toast = Some(Toast::error(format!("Login failed: {err}")));
                }
            }
            AppEvent::FilterScopeChecked(has_scope) => {
                self.has_filter_scope = has_scope;
                self.create_filter.has_filter_scope = has_scope;
            }
            AppEvent::FilterMatchCount {
                query,
                count,
                thread_ids,
            } => {
                if self.create_filter.open && self.create_filter.query_input.text().trim() == query
                {
                    self.create_filter.counting = false;
                    self.create_filter.match_count = Some(count);
                    self.create_filter.matching_thread_ids = thread_ids;
                }
            }
            AppEvent::AiSummaryReady {
                thread_id,
                latest_msg_id,
                summary,
            } => {
                self.ai_summaries.insert(
                    thread_id,
                    ThreadAiSummaryState::Ready {
                        summary,
                        latest_msg_id,
                        collapsed: false,
                    },
                );
            }
            AppEvent::AiSummaryFailed {
                thread_id,
                latest_msg_id,
                error,
            } => {
                self.ai_summaries.insert(
                    thread_id,
                    ThreadAiSummaryState::Error {
                        message: error.clone(),
                        latest_msg_id,
                    },
                );
                self.footer.toast = Some(Toast::error(format!("AI summary failed: {error}")));
            }
            AppEvent::AiDraftReplyReady {
                thread_id,
                msg_idx,
                reply_all,
                body,
            } => {
                self.ai_intent_task = None;
                self.ai_intent_kind = None;
                self.ai_intent_modal.close();
                if let Some(t) = self.cache.data.threads.get(&thread_id).cloned() {
                    if let Some(m) = t.messages.get(msg_idx).or_else(|| t.latest_message()) {
                        self.composer.open_reply(
                            &t.id,
                            m,
                            reply_all,
                            self.cache.data.profile_email.as_deref(),
                        );
                        self.composer.body.set_text(&body);
                        self.composer.dirty = true;
                        self.footer.toast =
                            Some(Toast::info("✦ Draft ready — review & C-↵ to send"));
                    }
                }
            }
            AppEvent::AiReviseReady { body } => {
                self.ai_intent_task = None;
                self.ai_intent_kind = None;
                self.ai_intent_modal.close();
                if self.composer.open {
                    self.composer.replace_body_preserving_undo(&body);
                    self.footer.toast = Some(Toast::info("✦ Revised draft (u in Normal undoes)"));
                }
            }
            AppEvent::AiIntentFailed(err) => {
                self.ai_intent_task = None;
                if self.ai_intent_modal.open {
                    self.ai_intent_modal.set_error(err.clone());
                }
                self.footer.toast = Some(Toast::error(format!("AI draft failed: {err}")));
            }
            AppEvent::AiNlSearchReady { query } => {
                self.footer.toast = Some(Toast::info(format!("✦ Gmail search: {query}")));
                self.state.push_search_history(&query);
                self.save_state();
                self.inbox.server_search_query = Some(query.clone());
                self.inbox.server_search_thread_ids.clear();
                self.tab_next_page_tokens.remove("__search__");
                self.inbox.cursor = 0;
                self.inbox.scroll = 0;
                self.return_to_inbox();
                self.spawn_search_threads(query);
            }
            AppEvent::AiNlSearchFailed(err) => {
                self.footer.toast = Some(Toast::error(format!("AI search failed: {err}")));
            }
            AppEvent::AgyPanesLoaded(panes) => {
                if self.agy_modal.open {
                    self.agy_modal.set_live_panes(panes);
                }
            }
            AppEvent::AgyModelsLoaded(models) => {
                if self.agy_modal.open {
                    self.agy_modal.set_models(models);
                }
            }
            AppEvent::SyncTaskDone => {
                self.pending_syncs = self.pending_syncs.saturating_sub(1);
            }
        }
    }

    // -----------------------------------------------------------------------
    // AI Chord, Summary, Draft/Revise, NL Search & AgyModal Helpers
    // -----------------------------------------------------------------------

    fn active_ai_chord_items(&self) -> Vec<AiChordItem> {
        match self.screen {
            Screen::Inbox => vec![
                AiChordItem::new("s", "Summary"),
                AiChordItem::new("w", "agy Split"),
                AiChordItem::new("W", "agy Tab"),
            ],
            Screen::ThreadDetail => {
                let mut items = vec![
                    AiChordItem::new("s", "Summary"),
                    AiChordItem::new("S", "Refresh"),
                    AiChordItem::new("r", "Draft Reply"),
                ];
                let multi_rcpt = self
                    .cache
                    .data
                    .threads
                    .get(&self.thread_view.thread_id)
                    .and_then(|t| t.messages.get(self.thread_view.focused_msg))
                    .is_some_and(|m| {
                        !m.is_draft()
                            && has_multiple_recipients(m, self.cache.data.profile_email.as_deref())
                    });
                if multi_rcpt {
                    items.push(AiChordItem::new("a", "Draft Reply All"));
                }
                items.push(AiChordItem::new("w", "agy Split"));
                items.push(AiChordItem::new("W", "agy Tab"));
                items
            }
        }
    }

    fn handle_ai_chord_key(&mut self, key: KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }
        match self.screen {
            Screen::Inbox => {
                let items = self.visible_inbox_items();
                let selected_thread = match items.get(self.inbox.cursor) {
                    Some(InboxItem::Thread(tid)) => self.cache.data.threads.get(tid).cloned(),
                    _ => None,
                };
                match key.code {
                    KeyCode::Char('s') => {
                        if let Some(t) = selected_thread {
                            self.open_thread_screen(&t);
                            self.trigger_or_toggle_thread_summary(false);
                        }
                    }
                    KeyCode::Char('w') => {
                        if let Some(t) = selected_thread {
                            self.open_agy_modal_for_thread(&t, false);
                        }
                    }
                    KeyCode::Char('W') => {
                        if let Some(t) = selected_thread {
                            self.open_agy_modal_for_thread(&t, true);
                        }
                    }
                    _ => {}
                }
            }
            Screen::ThreadDetail => match key.code {
                KeyCode::Char('s') => self.trigger_or_toggle_thread_summary(false),
                KeyCode::Char('S') => self.trigger_or_toggle_thread_summary(true),
                KeyCode::Char('r') => self.open_ai_draft_reply_modal(false),
                KeyCode::Char('a') => self.open_ai_draft_reply_modal(true),
                KeyCode::Char('w') => {
                    if let Some(t) = self
                        .cache
                        .data
                        .threads
                        .get(&self.thread_view.thread_id)
                        .cloned()
                    {
                        self.open_agy_modal_for_thread(&t, false);
                    }
                }
                KeyCode::Char('W') => {
                    if let Some(t) = self
                        .cache
                        .data
                        .threads
                        .get(&self.thread_view.thread_id)
                        .cloned()
                    {
                        self.open_agy_modal_for_thread(&t, true);
                    }
                }
                _ => {}
            },
        }
    }

    fn trigger_or_toggle_thread_summary(&mut self, force_refresh: bool) {
        let Some(thread) = self
            .cache
            .data
            .threads
            .get(&self.thread_view.thread_id)
            .cloned()
        else {
            return;
        };
        let latest_id = thread
            .latest_message()
            .map(|m| m.id.clone())
            .unwrap_or_default();

        if !force_refresh {
            if let Some(existing) = self.ai_summaries.get_mut(&thread.id) {
                match existing {
                    ThreadAiSummaryState::Loading { .. } => return,
                    ThreadAiSummaryState::Ready {
                        collapsed,
                        latest_msg_id,
                        ..
                    } if *latest_msg_id == latest_id => {
                        *collapsed = !*collapsed;
                        return;
                    }
                    _ => {}
                }
            }
        }

        // Ensure parsed bodies exist for transcript
        for m in &thread.messages {
            self.parsed_cache
                .entry(m.id.clone())
                .or_insert_with(|| ParsedMsgCache::from_message(m));
        }
        let parsed_snap: HashMap<String, ParsedMsgCache> = thread
            .messages
            .iter()
            .filter_map(|m| {
                self.parsed_cache
                    .get(&m.id)
                    .map(|p| (m.id.clone(), p.clone()))
            })
            .collect();

        let tid = thread.id.clone();
        self.ai_summaries.insert(
            tid.clone(),
            ThreadAiSummaryState::Loading {
                latest_msg_id: latest_id.clone(),
            },
        );
        self.thread_view.scroll = 0;

        let cfg = self.config.ai.to_agy_run_config();
        let user_email = self.cache.data.profile_email.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            match summarize_thread(&cfg, &thread, &parsed_snap, user_email.as_deref()).await {
                Ok(summary) => {
                    let _ = tx.send(AppEvent::AiSummaryReady {
                        thread_id: tid,
                        latest_msg_id: latest_id,
                        summary,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::AiSummaryFailed {
                        thread_id: tid,
                        latest_msg_id: latest_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn open_ai_draft_reply_modal(&mut self, reply_all: bool) {
        let Some(thread) = self
            .cache
            .data
            .threads
            .get(&self.thread_view.thread_id)
            .cloned()
        else {
            return;
        };
        let msg_idx = self
            .thread_view
            .focused_msg
            .min(thread.messages.len().saturating_sub(1));
        let Some(msg) = thread.messages.get(msg_idx) else {
            return;
        };
        if msg.is_draft() {
            self.footer.toast = Some(Toast::warning(
                "Focused message is a draft — open it with e and press q in Normal mode to revise",
            ));
            return;
        }
        if reply_all && !has_multiple_recipients(msg, self.cache.data.profile_email.as_deref()) {
            self.footer.toast = Some(Toast::info("Only one recipient — using Draft Reply"));
        }
        let actual_all =
            reply_all && has_multiple_recipients(msg, self.cache.data.profile_email.as_deref());
        let title = if actual_all {
            "Draft Reply All"
        } else {
            "Draft Reply"
        };
        self.ai_intent_kind = Some(PendingAiIntent::DraftReply {
            thread_id: thread.id.clone(),
            msg_idx,
            reply_all: actual_all,
        });
        self.ai_intent_modal.open_new(
            title,
            Some(format!("To: {} · {}", msg.from(), thread.subject())),
            "What should this reply say? (leave empty for auto-draft)",
        );
    }

    fn cancel_ai_intent_modal(&mut self) {
        if let Some(handle) = self.ai_intent_task.take() {
            handle.abort();
        }
        self.ai_intent_kind = None;
        self.ai_intent_modal.close();
    }

    fn submit_ai_intent(&mut self, intent: String) {
        let Some(kind) = self.ai_intent_kind.clone() else {
            self.ai_intent_modal.close();
            return;
        };
        if let Some(handle) = self.ai_intent_task.take() {
            handle.abort();
        }
        let cfg = self.config.ai.to_agy_run_config();
        let user_email = self.cache.data.profile_email.clone();
        let tx = self.event_tx.clone();

        match kind {
            PendingAiIntent::DraftReply {
                thread_id,
                msg_idx,
                reply_all,
            } => {
                let Some(thread) = self.cache.data.threads.get(&thread_id).cloned() else {
                    self.ai_intent_modal.close();
                    return;
                };
                for m in &thread.messages {
                    self.parsed_cache
                        .entry(m.id.clone())
                        .or_insert_with(|| ParsedMsgCache::from_message(m));
                }
                let parsed_snap: HashMap<String, ParsedMsgCache> = thread
                    .messages
                    .iter()
                    .filter_map(|m| {
                        self.parsed_cache
                            .get(&m.id)
                            .map(|p| (m.id.clone(), p.clone()))
                    })
                    .collect();
                let Some(target_msg) = thread
                    .messages
                    .get(msg_idx)
                    .or_else(|| thread.latest_message())
                    .cloned()
                else {
                    self.ai_intent_modal.close();
                    return;
                };

                self.ai_intent_modal
                    .start_loading("Drafting reply with agy...");
                self.ai_intent_task = Some(tokio::spawn(async move {
                    match draft_reply(
                        &cfg,
                        &thread,
                        &target_msg,
                        reply_all,
                        &intent,
                        &parsed_snap,
                        user_email.as_deref(),
                    )
                    .await
                    {
                        Ok(body) => {
                            let _ = tx.send(AppEvent::AiDraftReplyReady {
                                thread_id,
                                msg_idx,
                                reply_all,
                                body,
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::AiIntentFailed(format!("{err:#}")));
                        }
                    }
                }));
            }
            PendingAiIntent::ReviseComposer => {
                let current = self.composer.body.text();
                let subj = self.composer.subject.text();
                let to = self.composer.to.text();
                let excerpt = self
                    .composer
                    .thread_id
                    .as_deref()
                    .and_then(|tid| self.cache.data.threads.get(tid))
                    .map(|t| format_thread_transcript(t, &self.parsed_cache, 6_000));

                self.ai_intent_modal
                    .start_loading("Revising draft with agy...");
                self.ai_intent_task = Some(tokio::spawn(async move {
                    match revise_draft(
                        &cfg,
                        &current,
                        &subj,
                        &to,
                        excerpt.as_deref(),
                        &intent,
                        user_email.as_deref(),
                    )
                    .await
                    {
                        Ok(body) => {
                            let _ = tx.send(AppEvent::AiReviseReady { body });
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::AiIntentFailed(format!("{err:#}")));
                        }
                    }
                }));
            }
        }
    }

    fn spawn_ai_nl_search(&mut self, nl_query: String) {
        self.footer.toast = Some(Toast::info("✦ Translating search with AI..."));
        let cfg = self.config.ai.to_agy_run_config();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let user_email = self.cache.data.profile_email.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            match translate_nl_search(&cfg, &nl_query, &today, user_email.as_deref()).await {
                Ok(query) if !query.is_empty() => {
                    let _ = tx.send(AppEvent::AiNlSearchReady { query });
                }
                Ok(_) => {
                    let _ = tx.send(AppEvent::AiNlSearchFailed(
                        "AI returned an empty search query".to_string(),
                    ));
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::AiNlSearchFailed(format!("{err:#}")));
                }
            }
        });
    }

    fn open_agy_modal_for_thread(&mut self, thread: &Thread, default_new_tab: bool) {
        for m in &thread.messages {
            self.parsed_cache
                .entry(m.id.clone())
                .or_insert_with(|| ParsedMsgCache::from_message(m));
        }
        let ctx = build_thread_agy_context(thread, &self.parsed_cache);
        self.agy_modal
            .open_with_context(ctx, default_new_tab, Vec::new());

        let tx_panes = self.event_tx.clone();
        tokio::spawn(async move {
            let panes = discover_live_agy_panes().await;
            let _ = tx_panes.send(AppEvent::AgyPanesLoaded(panes));
        });
        let tx_models = self.event_tx.clone();
        let bin = self.config.ai.binary.clone();
        tokio::spawn(async move {
            let models = fetch_agy_models(&bin).await;
            let _ = tx_models.send(AppEvent::AgyModelsLoaded(models));
        });
    }

    fn edit_agy_modal_prompt_in_editor(&mut self) {
        let tmp_path =
            std::env::temp_dir().join(format!("gmail-dash-agy-prompt-{}.md", std::process::id()));
        let _ = std::fs::write(&tmp_path, self.agy_modal.prompt_input.text());
        self.clear_kitty_thread_images();
        let editor = self.config.effective_editor();
        match run_external_editor(&tmp_path, Some(&editor)) {
            Ok(()) => {
                if let Ok(updated) = std::fs::read_to_string(&tmp_path) {
                    self.agy_modal.prompt_input.set_text(updated.trim_end());
                }
                self.needs_full_redraw = true;
            }
            Err(err) => {
                self.needs_full_redraw = true;
                self.footer.toast = Some(Toast::error(format!("Editor error: {err}")));
            }
        }
        let _ = std::fs::remove_file(&tmp_path);
    }

    fn handle_paste(&mut self, text: &str) {
        if self.ai_intent_modal.open {
            self.ai_intent_modal.handle_paste(text);
            return;
        }
        if self.agy_modal.open {
            self.agy_modal.handle_paste(text);
            return;
        }
        if self.login_modal.open {
            let action = self.login_modal.handle_paste(text);
            self.handle_login_modal_action(action);
            return;
        }
        if self.create_filter.open {
            self.create_filter.query_input.insert_str(text);
            self.create_filter.dirty_since = Some(Instant::now());
            self.create_filter.match_count = None;
            return;
        }
        if self.search_modal.open {
            self.search_modal.input.insert_str(text);
            return;
        }
        if self.docs_reply.open {
            self.docs_reply.input.insert_str(text);
            return;
        }
        if self.composer.open {
            self.composer.active_input_mut().insert_str(text);
            self.composer.dirty = true;
            return;
        }
        match self.screen {
            Screen::Inbox if self.inbox.local_filter_active => {
                self.inbox.local_filter_input.insert_str(text);
                if !self.inbox.nl_search_mode {
                    self.inbox.local_filter_query = self.inbox.local_filter_input.text();
                    self.inbox.cursor = 0;
                    self.inbox.scroll = 0;
                }
            }
            Screen::ThreadDetail if self.thread_view.find_active => {
                self.thread_view.find_input.insert_str(text);
                self.thread_view.find_query = self.thread_view.find_input.text();
            }
            _ => {}
        }
    }

    fn handle_login_modal_action(&mut self, action: LoginModalAction) {
        match action {
            LoginModalAction::None => {}
            LoginModalAction::Close => {
                self.cancel_login_task();
            }
            LoginModalAction::SavePairAndStart {
                client_id,
                client_secret,
            } => match save_client_credentials_from_pair(&self.paths, &client_id, &client_secret) {
                Ok(saved_path) => {
                    self.config.client_secret_path = Some(saved_path);
                    let _ = self.config.save(&self.config_path);
                    self.login_modal.enter_step_authorize();
                    self.spawn_login_session();
                }
                Err(err) => {
                    self.login_modal.error = Some(format!("{err:#}"));
                }
            },
            LoginModalAction::SaveJsonAndStart(raw_json) => {
                match save_client_credentials_from_json(&self.paths, &raw_json) {
                    Ok((saved_path, _)) => {
                        self.config.client_secret_path = Some(saved_path);
                        let _ = self.config.save(&self.config_path);
                        self.login_modal.enter_step_authorize();
                        self.spawn_login_session();
                    }
                    Err(err) => {
                        self.login_modal.error = Some(format!("{err:#}"));
                    }
                }
            }
            LoginModalAction::SavePathAndStart(path) => {
                self.config.client_secret_path = Some(path);
                let resolved = self.config.resolved_client_secret_path(&self.paths);
                match ClientCredentials::load(&resolved) {
                    Ok(_) => {
                        let _ = self.config.save(&self.config_path);
                        self.login_modal.enter_step_authorize();
                        self.spawn_login_session();
                    }
                    Err(err) => {
                        self.login_modal.error = Some(format!("{err:#}"));
                    }
                }
            }
            LoginModalAction::ToggleScopes {
                calendar,
                drive,
                contacts,
                filters,
            } => {
                self.config.enable_calendar = calendar;
                self.config.enable_drive = drive;
                self.config.enable_contacts = contacts;
                self.config.enable_filters = filters;
                let _ = self.config.save(&self.config_path);
            }
            LoginModalAction::BackToCredentials => {
                self.cancel_login_task();
            }
            LoginModalAction::RestartSession => {
                self.spawn_login_session();
            }
            LoginModalAction::SubmitRedirect(pasted) => {
                if let Some(tx) = self.login_manual_tx.take() {
                    let _ = tx.send(pasted);
                } else {
                    self.login_modal.error = Some(
                        "Session expired — refreshing sign-in link, please try again".to_string(),
                    );
                    self.spawn_login_session();
                }
            }
            LoginModalAction::CopyAuthUrl(_) => {
                self.footer.toast = Some(Toast::success("Copied OAuth Sign-In URL"));
            }
            LoginModalAction::OpenAuthUrl(url) => {
                match open_url(&url, self.config.open_command.as_deref()) {
                    OpenUrlStatus::Opened { command } => {
                        self.footer.toast =
                            Some(Toast::info(format!("Opened Google Sign-In via {command}")));
                    }
                    OpenUrlStatus::Fallback { url, .. } => {
                        let _ = copy_to_clipboard(&url);
                        self.footer.toast = Some(Toast::warning(
                            "No browser opener; copied Google Sign-In URL to clipboard",
                        ));
                    }
                }
            }
        }
    }
}

/// Return `true` if `raw` is a Google Calendar URL that can be opened in `cal-dash`.
pub fn is_google_calendar_url(raw: &str) -> bool {
    matches!(
        classify_cross_dash_url(raw),
        CrossDashTarget::CalDash { .. }
    )
}

/// Locate the sibling `cal-dash` binary (same dir as current exe, `~/.local/bin`, or `$PATH`).
pub fn resolve_cal_dash_binary() -> Option<PathBuf> {
    resolve_sibling_binary("cal-dash")
}

/// Cleanly restore terminal and clear OSC 1337 / `kmux` badges based on exit kind.
///
/// On [`AppExit::Restart`], preserves `pin_icon` and `tab_name` so the pinned tab pill does not
/// flicker unpinned across exit-code-75 restarts. On [`AppExit::Quit`], clears all badges,
/// `pin_icon`, and window title cleanly.
pub fn cleanup_terminal_on_exit(exit: AppExit) {
    let mut stdout = io::stdout();
    let _ = stdout.write_all(encode_kitty_delete_all_data().as_bytes());
    let _ = delete_kitty_images(&mut stdout);
    match exit {
        AppExit::Restart => {
            let _ = clear_terminal_badges_on_restart(&mut stdout);
        }
        AppExit::Quit => {
            let _ = clear_terminal_badges_on_quit(&mut stdout);
        }
    }
    let _ = dash_ui::terminal::restore_terminal();
}

/// Return exit code for `AppExit`.
pub const fn exit_code_for(exit: AppExit) -> i32 {
    match exit {
        AppExit::Quit => 0,
        AppExit::Restart => EXIT_CODE_RESTART,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_calendar_url_detection_matches_calendar_hosts_only() {
        assert!(is_google_calendar_url(
            "https://calendar.google.com/calendar/event?eid=YWJjMTIzIG1lQGV4YW1wbGUuY29t"
        ));
        assert!(is_google_calendar_url(
            "https://calendar.google.com/calendar/u/0/r/eventedit/YWJjMTIz"
        ));
        assert!(is_google_calendar_url(
            "https://www.google.com/calendar/event?action=VIEW&eid=abc"
        ));
        assert!(is_google_calendar_url("http://calendar.google.com/"));

        assert!(!is_google_calendar_url(
            "https://docs.google.com/document/d/12345/edit"
        ));
        assert!(!is_google_calendar_url(
            "https://drive.google.com/file/d/12345/view"
        ));
        assert!(!is_google_calendar_url(
            "https://www.google.com/search?q=cal"
        ));
        assert!(!is_google_calendar_url("https://example.com/calendar"));
        assert!(!is_google_calendar_url("mailto:user@example.com"));
        assert!(!is_google_calendar_url("not a url"));
    }

    #[test]
    fn format_window_title_matches_pinned_tab_pattern() {
        let re = regex::Regex::new(r"^gmail(-dash)?([·(].*)?$").expect("valid regex");

        let zero = format_window_title(0);
        assert_eq!(zero, "gmail-dash");
        assert!(re.is_match(&zero));

        let three = format_window_title(3);
        assert_eq!(three, "gmail-dash·3");
        assert!(re.is_match(&three));
    }

    fn make_offline_test_app() -> App {
        let base = std::env::temp_dir().join(format!(
            "gmail_dash_app_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let paths = AppPaths::from_roots(
            base.join("cfg"),
            base.join("data"),
            base.join("cache"),
            None,
        );
        App::new(
            Config::default(),
            paths.config_file.clone(),
            paths,
            None,
            true,
            60,
        )
        .expect("offline test app")
    }

    #[test]
    fn pagination_append_updates_tokens_and_deduplicates_threads() {
        let mut app = make_offline_test_app();
        app.loading_more_tabs.insert("Primary".to_string());

        let t1 = Thread {
            id: "t1".to_string(),
            history_id: Some("10".to_string()),
            messages: vec![Message {
                id: "m1".to_string(),
                thread_id: "t1".to_string(),
                label_ids: vec!["INBOX".to_string()],
                snippet: "first".to_string(),
                history_id: None,
                internal_date: Some("2000".to_string()),
                payload: None,
                size_estimate: None,
            }],
        };
        let t2 = Thread {
            id: "t2".to_string(),
            history_id: Some("11".to_string()),
            messages: vec![Message {
                id: "m2".to_string(),
                thread_id: "t2".to_string(),
                label_ids: vec!["INBOX".to_string()],
                snippet: "older".to_string(),
                history_id: None,
                internal_date: Some("1000".to_string()),
                payload: None,
                size_estimate: None,
            }],
        };

        app.handle_app_event(AppEvent::TabThreadsLoaded {
            tab_name: "Primary".to_string(),
            thread_ids: vec!["t1".to_string()],
            threads: vec![t1],
            next_page_token: Some("page-2".to_string()),
            append: false,
            is_search: false,
        });
        assert_eq!(
            app.tab_next_page_tokens.get("Primary"),
            Some(&Some("page-2".to_string()))
        );

        app.loading_more_tabs.insert("Primary".to_string());
        app.handle_app_event(AppEvent::TabThreadsLoaded {
            tab_name: "Primary".to_string(),
            thread_ids: vec!["t1".to_string(), "t2".to_string()],
            threads: vec![t2],
            next_page_token: None,
            append: true,
            is_search: false,
        });
        assert!(!app.loading_more_tabs.contains("Primary"));
        assert_eq!(app.tab_next_page_tokens.get("Primary"), Some(&None));
        assert_eq!(
            app.cache.data.tab_thread_ids.get("Primary"),
            Some(&vec!["t1".to_string(), "t2".to_string()])
        );
    }

    #[test]
    fn thread_shift_n_jumps_prev_find_match_or_triggers_rsvp_decline() {
        let mut app = make_offline_test_app();
        app.screen = Screen::ThreadDetail;
        app.thread_view.thread_id = "t1".to_string();
        app.thread_view.find_query = "hello".to_string();
        app.thread_view.find_match_lines = vec![5, 12, 20];
        app.thread_view.find_match_idx = 2;

        // With active find matches, `N` jumps to previous find match
        app.handle_thread_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        assert_eq!(app.thread_view.find_match_idx, 1);
        assert_eq!(app.thread_view.scroll, 12);

        // Without active find, `N` triggers Calendar RSVP Decline (showing disabled toast)
        app.thread_view.find_query.clear();
        app.thread_view.find_match_lines.clear();
        let msg = Message {
            id: "m_ics".to_string(),
            thread_id: "t1".to_string(),
            label_ids: vec!["INBOX".to_string()],
            snippet: "invite".to_string(),
            history_id: None,
            internal_date: None,
            payload: None,
            size_estimate: None,
        };
        app.cache.data.threads.insert(
            "t1".to_string(),
            Thread {
                id: "t1".to_string(),
                history_id: None,
                messages: vec![msg],
            },
        );
        app.parsed_cache.insert(
            "m_ics".to_string(),
            ParsedMsgCache {
                parsed: Default::default(),
                ics: Some(crate::ics::IcsEvent {
                    uid: "ev-1".to_string(),
                    summary: "Standup".to_string(),
                    ..Default::default()
                }),
                docs: None,
                attachments: Vec::new(),
                plain_text: String::new(),
            },
        );
        app.thread_view.focused_msg = 0;

        app.handle_thread_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        let toast_msg = app
            .footer
            .toast
            .as_ref()
            .map(|t| t.message.as_str())
            .unwrap_or("");
        assert!(toast_msg.contains("Calendar RSVP disabled"));
    }

    #[test]
    fn dwell_based_category_seen_filters_older_teaser_threads() {
        let mut app = make_offline_test_app();
        let older_ms = 1_700_000_000_000i64; // 1_700_000_000s
        let newer_ms = 1_700_000_100_000i64; // 1_700_000_100s

        let t_old = Thread {
            id: "u_old".to_string(),
            history_id: None,
            messages: vec![Message {
                id: "m_old".to_string(),
                thread_id: "u_old".to_string(),
                label_ids: vec!["INBOX".to_string(), "UNREAD".to_string()],
                snippet: "old update".to_string(),
                history_id: None,
                internal_date: Some(older_ms.to_string()),
                payload: None,
                size_estimate: None,
            }],
        };
        let t_new = Thread {
            id: "u_new".to_string(),
            history_id: None,
            messages: vec![Message {
                id: "m_new".to_string(),
                thread_id: "u_new".to_string(),
                label_ids: vec!["INBOX".to_string(), "UNREAD".to_string()],
                snippet: "new update".to_string(),
                history_id: None,
                internal_date: Some(newer_ms.to_string()),
                payload: None,
                size_estimate: None,
            }],
        };
        app.cache.data.threads.insert("u_old".to_string(), t_old);
        app.cache.data.threads.insert("u_new".to_string(), t_new);
        app.cache.data.tab_thread_ids.insert(
            "Updates".to_string(),
            vec!["u_new".to_string(), "u_old".to_string()],
        );

        // Before dwell-seen: teaser shows 2 unread threads
        let items_before = app.visible_inbox_items();
        assert!(matches!(
            items_before.first(),
            Some(InboxItem::Teaser {
                unread_count: 2,
                ..
            })
        ));

        // Mark Updates seen at 1_700_000_050s: only u_new remains
        app.state.mark_category_seen("Updates", 1_700_000_050);
        let items_after = app.visible_inbox_items();
        assert!(matches!(
            items_after.first(),
            Some(InboxItem::Teaser {
                unread_count: 1,
                ..
            })
        ));
    }

    #[test]
    fn action_succeeded_with_minimal_modify_skeleton_preserves_opened_thread_body() {
        use crate::gmail::{Header, MessagePart, MessagePartBody};
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;

        let mut app = make_offline_test_app();
        let body_text = "Important unread email body content";
        let full_thread = Thread {
            id: "t_unread".to_string(),
            history_id: Some("100".to_string()),
            messages: vec![Message {
                id: "m_unread".to_string(),
                thread_id: "t_unread".to_string(),
                label_ids: vec!["INBOX".to_string(), "UNREAD".to_string()],
                snippet: body_text.to_string(),
                history_id: Some("100".to_string()),
                internal_date: Some("1700000000000".to_string()),
                payload: Some(MessagePart {
                    part_id: None,
                    mime_type: Some("text/plain".to_string()),
                    filename: None,
                    headers: vec![
                        Header {
                            name: "From".to_string(),
                            value: "alice@example.com".to_string(),
                        },
                        Header {
                            name: "Subject".to_string(),
                            value: "Quarterly Update".to_string(),
                        },
                    ],
                    body: Some(MessagePartBody {
                        attachment_id: None,
                        size: body_text.len() as u64,
                        data: Some(URL_SAFE_NO_PAD.encode(body_text.as_bytes())),
                    }),
                    parts: Vec::new(),
                }),
                size_estimate: Some(128),
            }],
        };

        app.cache
            .data
            .threads
            .insert(full_thread.id.clone(), full_thread.clone());
        app.open_thread_screen(&full_thread);
        assert!(app.needs_full_redraw);
        assert!(app.parsed_cache.contains_key("m_unread"));

        // Simulate Gmail `threads.modify` (mark_read) returning a minimal skeleton with NO payload/headers/snippet
        let skeleton = Thread {
            id: "t_unread".to_string(),
            history_id: Some("101".to_string()),
            messages: vec![Message {
                id: "m_unread".to_string(),
                thread_id: "t_unread".to_string(),
                label_ids: vec!["INBOX".to_string()],
                snippet: String::new(),
                history_id: None,
                internal_date: None,
                payload: None,
                size_estimate: None,
            }],
        };
        app.handle_app_event(AppEvent::ActionSucceeded {
            toast: "Marked as read".to_string(),
            updated_threads: vec![skeleton],
            removed_ids: Vec::new(),
        });

        let cached = app
            .cache
            .data
            .threads
            .get("t_unread")
            .expect("thread cached");
        assert!(!cached.is_unread(), "UNREAD label should be removed");
        assert_eq!(cached.subject(), "Quarterly Update");
        assert!(
            cached.has_full_bodies(),
            "full body payload must be preserved"
        );
        assert!(
            app.parsed_cache
                .get("m_unread")
                .is_some_and(|p| p.plain_text.contains("Important unread email body content")),
            "parsed body cache must remain intact"
        );
    }
}
