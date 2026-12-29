//! Application state, async per-note mutation queue, debounced background sync,
//! event loop, kitty-mux pinned-tab protocol, and keybinding dispatch for `keep-dash`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dash_ui::cross_dash::{
    build_target_args, classify_cross_dash_url, resolve_sibling_binary, spawn_in_kmux_tab,
};
use dash_ui::focus::{should_sync_on_focus_gain, FocusState};
use dash_ui::footer::{DynamicFooter, FooterModel, Toast};
use dash_ui::modals::{
    open_url, DiscardAction, DiscardModal, ExitAction, ExitModal, HelpModal, LinkPickerAction,
    LinkPickerModal, OpenUrlStatus, EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, copy_to_clipboard,
    emit_osc8_overlay_with_cursor, enter_terminal, restore_terminal, run_external_editor,
    set_notify_priority, set_pin_badge, set_pin_icon, set_tab_badge, set_window_title,
    HyperlinkRegistry,
};
use dash_ui::theme::{self, remap_buffer_to_latte, ThemeMode, ThemeWatcher};
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use rand::Rng;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::widgets::Widget;
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::backend::{
    is_auth_required_error, AuthStatus, CliBackend, CreateNoteRequest, NoteBackend, NoteLockPool,
    UpdateNoteRequest,
};
use crate::config::{AppPaths, Config};
use crate::diff::{
    diff_checklist, export_note_to_markdown, parse_edited_markdown, unescape_keep_markdown,
};
use crate::model::{
    filter_and_sort_notes, pinned_unchecked_count, ChecklistItem, Note, NoteColor, NoteKind,
    NoteTab,
};
use crate::state::AppState;
use crate::ui::login::{KeepLoginAction, KeepLoginModal};
use crate::ui::modals::{
    build_help_sections, BackendSearchAction, BackendSearchModal, ColorPickerAction,
    ColorPickerModal, FilterMenuAction, FilterMenuModal, PermanentDeleteAction,
    PermanentDeleteModal,
};
use crate::ui::stream::{
    apply_outer_margin, build_footer_hints, build_stream_stops, render_stream, EditHintKind,
    FooterHintContext, InlineEdit, NewNoteField, StreamRenderContext, StreamStop, StreamViewState,
    TabCounts,
};

/// Nerd Font `nf-md-lightbulb` (`󰌵`) icon for kitty-mux pinned tab pills.
pub const PIN_ICON_LIGHTBULB: &str = "\u{f0335}";

/// Debounce interval before triggering a background sync after mutations finish.
const SYNC_DEBOUNCE: Duration = Duration::from_millis(400);
/// Minimum staleness before triggering an immediate sync on terminal FocusGained.
const FOCUS_GAIN_MIN_STALE: Duration = Duration::from_secs(120);
/// Bounded wait timeout for flushing in-flight edits before exiting.
const FLUSH_ON_EXIT_TIMEOUT: Duration = Duration::from_secs(8);

/// Format the OSC 2 window title for `keep-dash` (`"keep-dash"` or `"keep-dash·N"`).
pub fn format_window_title(unchecked: usize) -> String {
    if unchecked == 0 {
        "keep-dash".to_string()
    } else {
        format!("keep-dash·{unchecked}")
    }
}

/// Application exit intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppExit {
    Quit,
    Restart,
}

/// Entry pushed onto the undo stack (`u`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoEntry {
    TrashedNote {
        note_id: String,
        title: String,
    },
    RemovedChecklistItem {
        note_id: String,
        text: String,
        checked: bool,
        index: usize,
    },
}

type NoteJobFuture = Pin<Box<dyn Future<Output = Result<Option<Note>>> + Send>>;
type NoteJobFn = Box<dyn FnOnce(Arc<dyn NoteBackend>) -> NoteJobFuture + Send>;

struct NoteJob {
    note_id: String,
    rollback: Option<Note>,
    toast: Option<String>,
    op: NoteJobFn,
}

#[derive(Debug)]
enum AppEvent {
    AuthStatusLoaded(Result<AuthStatus>),
    LoginCompleted {
        attempted_email: String,
        result: Result<AuthStatus>,
    },
    NotesLoaded(Result<Vec<Note>>),
    BackendSearchLoaded {
        query: String,
        result: Result<Vec<Note>>,
    },
    NoteCreated {
        temp_id: String,
        result: Result<Note>,
    },
    MutationCompleted {
        note_id: String,
        rollback: Option<Note>,
        toast: Option<String>,
        result: Result<Option<Note>>,
    },
    InitialNoteFetched {
        note_id: String,
        result: Result<Note>,
    },
}

/// Construct the configured [`CliBackend`] implementation.
pub fn build_backend(config: &Config) -> Arc<dyn NoteBackend> {
    Arc::new(CliBackend::new(config.cli.clone()))
}

pub struct App {
    pub config: Config,
    pub config_path: PathBuf,
    pub paths: AppPaths,
    pub state: AppState,
    pub backend: Arc<dyn NoteBackend>,
    pub lock_pool: Arc<NoteLockPool>,

    pub notes: Vec<Note>,
    pub stream: StreamViewState,

    pub help_modal: HelpModal,
    pub exit_modal: ExitModal,
    pub discard_modal: DiscardModal,
    pub link_picker: LinkPickerModal,
    pub color_picker: ColorPickerModal,
    pub filter_menu: FilterMenuModal,
    pub search_modal: BackendSearchModal,
    pub delete_modal: PermanentDeleteModal,
    pub login_modal: KeepLoginModal,

    pub cli_unconfigured: bool,
    pub authenticated: bool,
    pub authenticated_email: Option<String>,
    pub poll_interval_secs: u64,
    pub focus: FocusState,

    pub undo_stack: Vec<UndoEntry>,
    pub footer: FooterModel,
    pub theme_watcher: ThemeWatcher,
    pub hyperlinks: HyperlinkRegistry,

    pub initial_note_id: Option<String>,
    pub syncing: bool,
    pub last_synced_at: Option<Instant>,
    pub in_flight_mutations: usize,
    pending_note_ops: HashMap<String, usize>,
    note_queues: HashMap<String, mpsc::UnboundedSender<NoteJob>>,
    next_temp_seq: u64,

    pub last_badge_count: Option<usize>,
    pub last_cursor_mode: Option<ViMode>,
    pub exit_requested: Option<AppExit>,
    pub needs_full_redraw: bool,

    event_tx: mpsc::UnboundedSender<AppEvent>,
    event_rx: mpsc::UnboundedReceiver<AppEvent>,
    debounce_sync_deadline: Option<Instant>,
    last_auto_sync: Instant,
}

impl App {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        paths: AppPaths,
        initial_note_id: Option<String>,
        poll_interval_secs: u64,
    ) -> Result<Self> {
        paths.ensure_dirs()?;
        let state = AppState::load(&paths.state_file).unwrap_or_default();
        let backend = build_backend(&config);
        Self::with_backend(
            config,
            config_path,
            paths,
            state,
            backend,
            initial_note_id,
            poll_interval_secs,
        )
    }

    pub fn with_backend(
        config: Config,
        config_path: PathBuf,
        paths: AppPaths,
        state: AppState,
        backend: Arc<dyn NoteBackend>,
        initial_note_id: Option<String>,
        poll_interval_secs: u64,
    ) -> Result<Self> {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let cli_unconfigured = config.cli.is_unconfigured();
        let mut app = Self {
            config,
            config_path,
            paths,
            state,
            backend,
            lock_pool: Arc::new(NoteLockPool::new()),
            notes: Vec::new(),
            stream: StreamViewState::default(),
            help_modal: HelpModal::new(build_help_sections()),
            exit_modal: ExitModal::for_app("keep-dash"),
            discard_modal: DiscardModal::default(),
            link_picker: LinkPickerModal::default(),
            color_picker: ColorPickerModal::default(),
            filter_menu: FilterMenuModal::default(),
            search_modal: BackendSearchModal::default(),
            delete_modal: PermanentDeleteModal::default(),
            login_modal: KeepLoginModal::new(),
            cli_unconfigured,
            authenticated: false,
            authenticated_email: None,
            poll_interval_secs,
            focus: FocusState::new(),
            undo_stack: Vec::new(),
            footer: FooterModel::default(),
            theme_watcher: ThemeWatcher::new(),
            hyperlinks: HyperlinkRegistry::new(),
            initial_note_id,
            syncing: false,
            last_synced_at: None,
            in_flight_mutations: 0,
            pending_note_ops: HashMap::new(),
            note_queues: HashMap::new(),
            next_temp_seq: 1,
            last_badge_count: None,
            last_cursor_mode: None,
            exit_requested: None,
            needs_full_redraw: false,
            event_tx,
            event_rx,
            debounce_sync_deadline: None,
            last_auto_sync: Instant::now(),
        };

        app.init_terminal_pin();
        app.publish_badges(true);
        if app.cli_unconfigured {
            app.footer.toast = Some(Toast::warning(format!(
                "Configure [cli] command in {}",
                app.config_path.display()
            )));
        } else {
            app.spawn_auth_check();
        }
        Ok(app)
    }

    pub fn save_state(&self) {
        let _ = self.state.save(&self.paths.state_file);
    }

    // -----------------------------------------------------------------------
    // kitty-mux Pinned Tab Protocol & OSC 2 Title
    // -----------------------------------------------------------------------

    fn init_terminal_pin(&self) {
        let mut stdout = io::stdout();
        let _ = set_pin_icon(&mut stdout, PIN_ICON_LIGHTBULB);
        // Clear any stale non-pinned vars so we never render duplicate badges or invalid priority
        let _ = set_tab_badge(&mut stdout, "");
        let _ = set_notify_priority(&mut stdout, "");
        let _ = set_window_title(&mut stdout, "keep-dash");
    }

    pub fn publish_badges(&mut self, force: bool) {
        let unchecked = pinned_unchecked_count(&self.notes);
        if !force && self.last_badge_count == Some(unchecked) {
            return;
        }
        self.last_badge_count = Some(unchecked);

        let badge = if unchecked > 0 {
            unchecked.to_string()
        } else {
            String::new()
        };
        let title = format_window_title(unchecked);

        // Publish ONLY `pin_badge` (never `tab_badge` or `"normal"` `notify_priority`).
        let mut stdout = io::stdout();
        let _ = set_pin_badge(&mut stdout, &badge);
        let _ = set_window_title(&mut stdout, &title);
    }

    // -----------------------------------------------------------------------
    // Main Event Loop
    // -----------------------------------------------------------------------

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

            // Drain async backend events
            while let Ok(ev) = self.event_rx.try_recv() {
                self.handle_app_event(ev);
            }

            // Fire debounced sync once mutations have settled
            if let Some(deadline) = self.debounce_sync_deadline {
                if Instant::now() >= deadline && self.in_flight_mutations == 0 && !self.syncing {
                    self.debounce_sync_deadline = None;
                    self.spawn_sync(false);
                }
            }

            // Focus-aware adaptive periodic background refresh (disabled when poll_interval_secs == 0)
            if self.poll_interval_secs > 0 {
                let focused_active = Duration::from_secs(self.poll_interval_secs);
                let unfocused_idle = Duration::from_secs(7200u64.max(self.poll_interval_secs));
                let interval = self.focus.sync_interval(focused_active, unfocused_idle);
                if self.last_auto_sync.elapsed() >= interval
                    && self.authenticated
                    && !self.cli_unconfigured
                    && self.in_flight_mutations == 0
                    && !self.syncing
                    && self.stream.inline_edit.is_none()
                    && !self.login_modal.open
                {
                    self.last_auto_sync = Instant::now();
                    self.spawn_sync(false);
                }
            }

            // Poll theme file, focus blink, and update spinner / toast state
            self.focus.tick();
            let theme_mode = self.theme_watcher.poll();
            self.footer.syncing = self.syncing || self.in_flight_mutations > 0;
            if self.footer.syncing {
                self.footer.tick_spinner();
            }
            if self.login_modal.open {
                self.login_modal.tick();
            }
            self.footer.prune_expired_toast();

            if self.needs_full_redraw {
                terminal.clear()?;
                self.needs_full_redraw = false;
            }

            // Render frame
            self.hyperlinks.clear();
            let mut desired_cursor: Option<(u16, u16)> = None;
            let mut desired_vi_mode: Option<ViMode> = None;

            let completed = terminal.draw(|frame| {
                let area = frame.area();
                let (cursor, vmode) = self.render_frame(area, frame.buffer_mut());
                desired_cursor = cursor;
                desired_vi_mode = vmode;

                if let Some((cx, cy)) = cursor {
                    frame.set_cursor_position((cx, cy));
                }

                if theme_mode == ThemeMode::Light {
                    remap_buffer_to_latte(frame.buffer_mut());
                }
            })?;

            // Post-render overlays: OSC 8 hyperlinks (restoring cursor) + Vi cursor shape
            {
                let mut stdout = io::stdout();
                let _ = emit_osc8_overlay_with_cursor(
                    &mut stdout,
                    completed.buffer,
                    &self.hyperlinks,
                    desired_cursor,
                );

                if desired_vi_mode != self.last_cursor_mode {
                    let target = desired_vi_mode.unwrap_or(ViMode::Normal);
                    let _ = dash_ui::vi_input::emit_cursor_shape(&mut stdout, target);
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
                        if self.poll_interval_secs > 0
                            && self.authenticated
                            && !self.cli_unconfigured
                            && !self.syncing
                            && self.in_flight_mutations == 0
                            && self.stream.inline_edit.is_none()
                            && !self.login_modal.open
                            && should_sync_on_focus_gain(self.last_synced_at, FOCUS_GAIN_MIN_STALE)
                        {
                            self.last_auto_sync = Instant::now();
                            self.spawn_sync(false);
                        }
                    }
                    Event::FocusLost => {
                        self.focus.on_focus_lost();
                    }
                    _ => {}
                }
            }
        }

        // Flush any queued/in-flight mutations before exiting so recent edits are never lost
        self.debounce_sync_deadline = None;
        self.flush_pending_mutations(terminal, FLUSH_ON_EXIT_TIMEOUT)
            .await;

        self.save_state();
        Ok(self.exit_requested.unwrap_or(AppExit::Quit))
    }

    /// Gracefully flush all queued/in-flight per-note mutations before shutdown,
    /// rendering a brief status message while waiting (bounded by `timeout`).
    pub async fn flush_pending_mutations<B: ratatui::backend::Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        timeout: Duration,
    ) {
        if self.in_flight_mutations == 0 {
            return;
        }
        let deadline = Instant::now() + timeout;
        while self.in_flight_mutations > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            self.footer.syncing = true;
            self.footer.sync_label = Some("Flushing pending edits...".to_string());
            self.footer.tick_spinner();
            let theme_mode = self.theme_watcher.mode();
            let _ = terminal.draw(|frame| {
                let area = frame.area();
                let _ = self.render_frame(area, frame.buffer_mut());
                if theme_mode == ThemeMode::Light {
                    remap_buffer_to_latte(frame.buffer_mut());
                }
            });

            let step = (deadline - now).min(Duration::from_millis(80));
            match tokio::time::timeout(step, self.event_rx.recv()).await {
                Ok(Some(ev)) => {
                    self.handle_app_event(ev);
                    while let Ok(more) = self.event_rx.try_recv() {
                        self.handle_app_event(more);
                    }
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
        self.footer.sync_label = None;
    }

    // -----------------------------------------------------------------------
    // Visible Notes & Focus Helpers
    // -----------------------------------------------------------------------

    fn visible_notes(&self) -> Vec<&Note> {
        if self.stream.backend_search_query.is_some() {
            let mut list: Vec<&Note> = self
                .stream
                .backend_search_notes
                .iter()
                .filter(|n| match self.state.color_filter {
                    Some(c) => n.color == c,
                    None => true,
                })
                .filter(|n| n.matches_query(&self.stream.local_filter_query))
                .collect();
            list.sort_by(|a, b| {
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            list
        } else {
            filter_and_sort_notes(
                &self.notes,
                self.state.active_tab,
                self.state.color_filter,
                &self.stream.local_filter_query,
            )
        }
    }

    fn current_stops(&self) -> Vec<StreamStop> {
        let vis = self.visible_notes();
        let folded_set = self.state.folded_id_set();
        build_stream_stops(&vis, &folded_set, self.state.hide_completed)
    }

    fn clamp_cursor(&mut self) {
        let count = self.current_stops().len();
        if count == 0 {
            self.stream.cursor = 0;
        } else if self.stream.cursor >= count {
            self.stream.cursor = count - 1;
        }
    }

    fn focused_stop(&self) -> Option<StreamStop> {
        let stops = self.current_stops();
        stops.get(self.stream.cursor).cloned()
    }

    fn focused_note(&self) -> Option<&Note> {
        let stop = self.focused_stop()?;
        self.find_note(&stop.note_id)
    }

    fn find_note(&self, note_id: &str) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == note_id).or_else(|| {
            self.stream
                .backend_search_notes
                .iter()
                .find(|n| n.id == note_id)
        })
    }

    fn find_note_mut(&mut self, note_id: &str) -> Option<&mut Note> {
        self.notes.iter_mut().find(|n| n.id == note_id)
    }

    fn focus_stop_target(&mut self, note_id: &str, item_id: Option<&str>) {
        let stops = self.current_stops();
        if let Some(iid) = item_id {
            if let Some(pos) = stops
                .iter()
                .position(|s| s.note_id == note_id && s.item_id.as_deref() == Some(iid))
            {
                self.stream.cursor = pos;
                return;
            }
        }
        if let Some(pos) = stops.iter().position(|s| s.note_id == note_id) {
            self.stream.cursor = pos;
        } else {
            self.clamp_cursor();
        }
    }

    fn focus_note_by_id(&mut self, note_id: &str) -> bool {
        let Some(note) = self.find_note(note_id).cloned() else {
            return false;
        };

        // Ensure the note is visible under the active tab & color filter
        let target_tab = if note.trashed {
            NoteTab::Trash
        } else if note.archived {
            NoteTab::Archive
        } else {
            NoteTab::All
        };
        if self.state.active_tab != target_tab {
            self.state.active_tab = target_tab;
        }
        if let Some(cf) = self.state.color_filter {
            if cf != note.color {
                self.state.color_filter = None;
            }
        }
        // Unfold if folded (required for --note <id>)
        if self.state.unfold(note_id) {
            self.save_state();
        }
        self.save_state();

        let stops = self.current_stops();
        if let Some(pos) = stops.iter().position(|s| s.note_id == note_id) {
            self.stream.cursor = pos;
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_frame(
        &mut self,
        area: Rect,
        buf: &mut ratatui::buffer::Buffer,
    ) -> (Option<(u16, u16)>, Option<ViMode>) {
        if area.height < 4 || area.width < 12 {
            return (None, None);
        }

        // Clear full terminal area with transparent Color::Reset so outer margins stay clean
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
            }
        }

        // Apply uniform 1-column outer horizontal margin across header, card stream, and footer
        let content_area = apply_outer_margin(area);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(2)])
            .split(content_area);
        let main_area = chunks[0];
        let footer_area = chunks[1];

        let stops = self.current_stops();
        if !stops.is_empty() && self.stream.cursor >= stops.len() {
            self.stream.cursor = stops.len() - 1;
        } else if stops.is_empty() {
            self.stream.cursor = 0;
        }

        // Compute footer summary & context-sensitive hints
        self.update_footer_model(&stops);

        // Render card stream
        let mut cursor_pos: Option<(u16, u16)> = None;
        let mut active_vi_mode: Option<ViMode> = None;

        {
            let tab_counts = TabCounts::from_notes(&self.notes);
            let folded_set = self.state.folded_id_set();
            let visible_notes: Vec<Note> = self.visible_notes().into_iter().cloned().collect();
            let note_refs: Vec<&Note> = visible_notes.iter().collect();
            let mut ctx = StreamRenderContext {
                active_tab: self.state.active_tab,
                tab_counts,
                color_filter: self.state.color_filter,
                hide_completed: self.state.hide_completed,
                folded_ids: &folded_set,
                visible_notes: &note_refs,
                stops: &stops,
                syncing: self.syncing || self.in_flight_mutations > 0,
                spinner_tick: self.footer.spinner_tick,
                last_synced_at: self.last_synced_at,
                state: &mut self.stream,
                hyperlinks: &mut self.hyperlinks,
            };
            if let Some(c) = render_stream(main_area, buf, &mut ctx) {
                cursor_pos = Some(c);
                if self.stream.local_filter_active {
                    active_vi_mode = Some(self.stream.local_filter_input.mode());
                } else if let Some(ref edit) = self.stream.inline_edit {
                    active_vi_mode = Some(edit.active_vi_mode());
                }
            }
        }

        // Render 2-row dynamic footer
        DynamicFooter::new(&self.footer).render(footer_area, buf);

        // Render floating transparent modals (top-most wins cursor)
        if self.search_modal.open {
            if let Some(c) = self.search_modal.render(area, buf) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.search_modal.input.mode());
            }
        }
        if self.color_picker.open {
            self.color_picker.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }
        if self.filter_menu.open {
            self.filter_menu.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }
        if self.link_picker.open {
            self.link_picker.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }
        if self.delete_modal.open {
            self.delete_modal.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }
        if self.discard_modal.open {
            self.discard_modal.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }
        if self.login_modal.open {
            if let Some(c) = self.login_modal.render(area, buf, &mut self.hyperlinks) {
                cursor_pos = Some(c);
                active_vi_mode = Some(self.login_modal.active_vi_mode());
            } else {
                cursor_pos = None;
                active_vi_mode = None;
            }
        }
        if self.help_modal.open {
            self.help_modal.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }
        if self.exit_modal.open {
            self.exit_modal.render(area, buf);
            cursor_pos = None;
            active_vi_mode = None;
        }

        (cursor_pos, active_vi_mode)
    }

    fn update_footer_model(&mut self, stops: &[StreamStop]) {
        let note_count = self.visible_notes().len();
        let has_notes = note_count > 0;
        let pinned_unchecked = pinned_unchecked_count(&self.notes);

        self.footer.summary = if let Some(ref sq) = self.stream.backend_search_query {
            format!("Search \"{sq}\" · {note_count} results")
        } else {
            let tab_label = self.state.active_tab.label();
            let color_suffix = self
                .state
                .color_filter
                .map(|c| format!(" · {}", c.label()))
                .unwrap_or_default();
            if pinned_unchecked > 0 {
                format!(
                    "{tab_label}{color_suffix} · {note_count} notes ({pinned_unchecked} pinned open)"
                )
            } else {
                format!("{tab_label}{color_suffix} · {note_count} notes")
            }
        };

        let editing_mode = if self.stream.local_filter_active {
            Some(EditHintKind::LocalFilter)
        } else {
            self.stream
                .inline_edit
                .as_ref()
                .map(InlineEdit::edit_hint_kind)
        };

        let focused_stop = stops.get(self.stream.cursor);
        let focused_note = focused_stop.and_then(|s| self.find_note(&s.note_id));
        let focused_has_item = focused_stop.is_some_and(|s| s.item_id.is_some());
        let focused_is_folded = focused_note.is_some_and(|n| self.state.is_folded(&n.id));
        let focused_can_reorder = focused_note.is_some_and(|n| {
            n.kind == NoteKind::Checklist
                && n.visible_item_indices(self.state.hide_completed).len() > 1
        });
        let focused_has_completed = focused_note.is_some_and(|n| n.checked_count() > 0);
        let has_active_filter_or_search = !self.stream.local_filter_query.is_empty()
            || self.stream.backend_search_query.is_some()
            || self.state.color_filter.is_some();

        let ctx = FooterHintContext {
            tab: self.state.active_tab,
            is_authenticated: self.authenticated,
            has_notes,
            focused_kind: focused_note.map(|n| n.kind),
            focused_is_folded,
            focused_has_item,
            focused_can_reorder,
            focused_has_completed,
            focused_is_pinned: focused_note.is_some_and(|n| n.pinned),
            focused_is_archived: focused_note.is_some_and(|n| n.archived),
            hide_completed: self.state.hide_completed,
            can_undo: !self.undo_stack.is_empty(),
            has_active_filter_or_search,
            editing_mode,
        };
        self.footer.hints = build_footer_hints(ctx);
    }

    // -----------------------------------------------------------------------
    // Async Backend Operations & Per-Note Mutation Queue
    // -----------------------------------------------------------------------

    fn spawn_auth_check(&mut self) {
        if self.cli_unconfigured {
            return;
        }
        self.syncing = true;
        self.footer.sync_label = Some("Checking sign-in...".to_string());
        let backend = Arc::clone(&self.backend);
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = backend.auth_status().await;
            let _ = tx.send(AppEvent::AuthStatusLoaded(res));
        });
    }

    fn spawn_login(&mut self, email: String, token: String) {
        let backend = Arc::clone(&self.backend);
        let tx = self.event_tx.clone();
        let attempted_email = email.clone();
        tokio::spawn(async move {
            let res = backend.login(&email, &token).await;
            let _ = tx.send(AppEvent::LoginCompleted {
                attempted_email,
                result: res,
            });
        });
    }

    fn spawn_sync(&mut self, show_toast: bool) {
        if self.cli_unconfigured {
            if show_toast {
                self.footer.toast = Some(Toast::warning(format!(
                    "Configure [cli] command in {}",
                    self.config_path.display()
                )));
            }
            return;
        }
        if self.syncing {
            return;
        }
        self.syncing = true;
        self.footer.sync_label = Some(if show_toast {
            "Syncing notes...".to_string()
        } else {
            "Syncing...".to_string()
        });
        let backend = Arc::clone(&self.backend);
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = backend.list().await;
            let _ = tx.send(AppEvent::NotesLoaded(res));
        });
    }

    fn spawn_backend_search(&mut self, query: String) {
        if self.cli_unconfigured {
            self.footer.toast = Some(Toast::warning(format!(
                "Configure [cli] command in {}",
                self.config_path.display()
            )));
            return;
        }
        self.syncing = true;
        self.footer.sync_label = Some("Searching...".to_string());
        let backend = Arc::clone(&self.backend);
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = backend.search(&query).await;
            let _ = tx.send(AppEvent::BackendSearchLoaded { query, result: res });
        });
    }

    fn enqueue_note_mutation<F, Fut>(
        &mut self,
        note_id: String,
        rollback: Option<Note>,
        toast: Option<String>,
        op: F,
    ) where
        F: FnOnce(Arc<dyn NoteBackend>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Option<Note>>> + Send + 'static,
    {
        self.in_flight_mutations += 1;
        *self.pending_note_ops.entry(note_id.clone()).or_insert(0) += 1;

        let queue_tx = self
            .note_queues
            .entry(note_id.clone())
            .or_insert_with(|| {
                let (qtx, mut qrx) = mpsc::unbounded_channel::<NoteJob>();
                let backend = Arc::clone(&self.backend);
                let lock_pool = Arc::clone(&self.lock_pool);
                let ev_tx = self.event_tx.clone();
                tokio::spawn(async move {
                    while let Some(job) = qrx.recv().await {
                        let _guard = lock_pool.acquire(&job.note_id).await;
                        let result = (job.op)(Arc::clone(&backend)).await;
                        let _ = ev_tx.send(AppEvent::MutationCompleted {
                            note_id: job.note_id,
                            rollback: job.rollback,
                            toast: job.toast,
                            result,
                        });
                    }
                });
                qtx
            })
            .clone();

        let job = NoteJob {
            note_id,
            rollback,
            toast,
            op: Box::new(move |b| Box::pin(op(b))),
        };
        let _ = queue_tx.send(job);
    }

    fn handle_app_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::AuthStatusLoaded(res) => {
                self.syncing = false;
                self.footer.sync_label = None;
                match res {
                    Ok(status) => {
                        self.authenticated = status.authenticated;
                        self.authenticated_email = status.email.clone();
                        if status.authenticated {
                            self.spawn_sync(false);
                        } else {
                            self.login_modal.open_with_email(status.email.as_deref());
                        }
                    }
                    Err(err) => {
                        self.authenticated = false;
                        if is_auth_required_error(&err) {
                            self.login_modal
                                .open_with_email(self.authenticated_email.as_deref());
                        } else {
                            self.footer.toast =
                                Some(Toast::error(format!("Auth check failed: {err:#}")));
                        }
                    }
                }
            }
            AppEvent::LoginCompleted {
                attempted_email,
                result,
            } => match result {
                Ok(status) => {
                    let email = status.email.unwrap_or(attempted_email);
                    self.authenticated = true;
                    self.authenticated_email = Some(email.clone());
                    self.login_modal.close();
                    self.footer.toast = Some(Toast::success(format!("Signed in as {email}")));
                    self.spawn_sync(false);
                }
                Err(err) => {
                    self.login_modal.set_error(format!("{err:#}"));
                }
            },
            AppEvent::NotesLoaded(res) => {
                self.syncing = false;
                self.footer.sync_label = None;
                match res {
                    Ok(remote_notes) => {
                        self.authenticated = true;
                        self.last_synced_at = Some(Instant::now());
                        let prev_focus = self.focused_stop();
                        // Preserve locally-edited notes that still have mutations in flight
                        let mut merged = remote_notes;
                        for (nid, &pending) in &self.pending_note_ops {
                            if pending > 0 {
                                if let Some(local) = self.notes.iter().find(|n| &n.id == nid) {
                                    if let Some(slot) = merged.iter_mut().find(|n| &n.id == nid) {
                                        *slot = local.clone();
                                    } else {
                                        merged.push(local.clone());
                                    }
                                }
                            }
                        }
                        self.notes = merged;
                        let valid_ids: HashSet<&str> =
                            self.notes.iter().map(|n| n.id.as_str()).collect();
                        if self.state.prune_folded_ids(&valid_ids) {
                            self.save_state();
                        }
                        self.publish_badges(false);

                        if let Some(target_id) = self.initial_note_id.take() {
                            if !self.focus_note_by_id(&target_id) {
                                let backend = Arc::clone(&self.backend);
                                let tx = self.event_tx.clone();
                                tokio::spawn(async move {
                                    let res = backend.get(&target_id).await;
                                    let _ = tx.send(AppEvent::InitialNoteFetched {
                                        note_id: target_id,
                                        result: res,
                                    });
                                });
                            }
                        } else if let Some(stop) = prev_focus {
                            self.focus_stop_target(&stop.note_id, stop.item_id.as_deref());
                        } else {
                            self.clamp_cursor();
                        }
                    }
                    Err(err) => {
                        if is_auth_required_error(&err) {
                            self.authenticated = false;
                            self.login_modal
                                .open_with_email(self.authenticated_email.as_deref());
                            self.footer.toast =
                                Some(Toast::warning("Sign in required for Google Keep"));
                        } else {
                            self.footer.toast = Some(Toast::error(format!("Load failed: {err:#}")));
                        }
                    }
                }
            }
            AppEvent::InitialNoteFetched { note_id, result } => match result {
                Ok(note) => {
                    self.upsert_note(note);
                    self.focus_note_by_id(&note_id);
                    self.publish_badges(false);
                }
                Err(err) => {
                    self.footer.toast = Some(Toast::warning(format!(
                        "Could not open note `{note_id}`: {err:#}"
                    )));
                }
            },
            AppEvent::BackendSearchLoaded { query, result } => {
                self.syncing = false;
                self.footer.sync_label = None;
                match result {
                    Ok(found) => {
                        let n = found.len();
                        self.stream.backend_search_query = Some(query.clone());
                        self.stream.backend_search_notes = found;
                        self.stream.cursor = 0;
                        self.stream.scroll_y = 0;
                        self.footer.toast = Some(Toast::info(format!(
                            "Found {n} note{} for \"{query}\"",
                            if n == 1 { "" } else { "s" }
                        )));
                    }
                    Err(err) => {
                        if is_auth_required_error(&err) {
                            self.authenticated = false;
                            self.login_modal
                                .open_with_email(self.authenticated_email.as_deref());
                            self.footer.toast =
                                Some(Toast::warning("Sign in required for Google Keep"));
                        } else {
                            self.footer.toast =
                                Some(Toast::error(format!("Search failed: {err:#}")));
                        }
                    }
                }
            }
            AppEvent::NoteCreated { temp_id, result } => {
                self.in_flight_mutations = self.in_flight_mutations.saturating_sub(1);
                match result {
                    Ok(created) => {
                        let new_id = created.id.clone();
                        let was_focused = self.focused_stop().is_some_and(|s| s.note_id == temp_id);
                        if let Some(slot) = self.notes.iter_mut().find(|n| n.id == temp_id) {
                            *slot = created;
                        } else {
                            self.notes.push(created);
                        }
                        if was_focused {
                            self.focus_stop_target(&new_id, None);
                        }
                        self.publish_badges(false);
                        self.debounce_sync_deadline = Some(Instant::now() + SYNC_DEBOUNCE);
                        self.footer.toast = Some(Toast::success("Created note"));
                    }
                    Err(err) => {
                        self.notes.retain(|n| n.id != temp_id);
                        self.clamp_cursor();
                        if is_auth_required_error(&err) {
                            self.authenticated = false;
                            self.login_modal
                                .open_with_email(self.authenticated_email.as_deref());
                            self.footer.toast =
                                Some(Toast::warning("Sign in required for Google Keep"));
                        } else {
                            self.footer.toast =
                                Some(Toast::error(format!("Create failed: {err:#}")));
                        }
                    }
                }
            }
            AppEvent::MutationCompleted {
                note_id,
                rollback,
                toast,
                result,
            } => {
                self.in_flight_mutations = self.in_flight_mutations.saturating_sub(1);
                let remaining = match self.pending_note_ops.get_mut(&note_id) {
                    Some(cnt) => {
                        *cnt = cnt.saturating_sub(1);
                        let r = *cnt;
                        if r == 0 {
                            self.pending_note_ops.remove(&note_id);
                        }
                        r
                    }
                    None => 0,
                };

                match result {
                    Ok(Some(server_note)) => {
                        if remaining == 0 {
                            let prev_focus = self.focused_stop();
                            // If focused item had an optimistic temporary ID, preserve positional index
                            let prev_item_pos = prev_focus.as_ref().and_then(|s| {
                                if s.note_id == note_id {
                                    let iid = s.item_id.as_deref()?;
                                    self.find_note(&note_id)?
                                        .items
                                        .iter()
                                        .position(|it| it.id == iid)
                                } else {
                                    None
                                }
                            });

                            self.upsert_note(server_note);

                            if let Some(stop) = prev_focus {
                                if stop.note_id == note_id {
                                    let target_item = stop.item_id.as_deref().and_then(|iid| {
                                        let note = self.find_note(&note_id)?;
                                        if note.items.iter().any(|it| it.id == iid) {
                                            Some(iid.to_string())
                                        } else {
                                            prev_item_pos
                                                .and_then(|p| note.items.get(p))
                                                .map(|it| it.id.clone())
                                        }
                                    });
                                    self.focus_stop_target(&note_id, target_item.as_deref());
                                }
                            }
                            self.publish_badges(false);
                        }
                        if let Some(msg) = toast {
                            if !msg.is_empty() {
                                self.footer.toast = Some(Toast::success(msg));
                            }
                        }
                        self.debounce_sync_deadline = Some(Instant::now() + SYNC_DEBOUNCE);
                    }
                    Ok(None) => {
                        self.notes.retain(|n| n.id != note_id);
                        self.stream.backend_search_notes.retain(|n| n.id != note_id);
                        self.state.unfold(&note_id);
                        self.clamp_cursor();
                        self.publish_badges(false);
                        if let Some(msg) = toast {
                            if !msg.is_empty() {
                                self.footer.toast = Some(Toast::success(msg));
                            }
                        }
                        self.debounce_sync_deadline = Some(Instant::now() + SYNC_DEBOUNCE);
                    }
                    Err(err) => {
                        if remaining == 0 {
                            if let Some(prev) = rollback {
                                self.upsert_note(prev);
                            }
                            self.clamp_cursor();
                            self.publish_badges(false);
                        }
                        if is_auth_required_error(&err) {
                            self.authenticated = false;
                            self.login_modal
                                .open_with_email(self.authenticated_email.as_deref());
                            self.footer.toast =
                                Some(Toast::warning("Sign in required for Google Keep"));
                        } else {
                            self.debounce_sync_deadline = Some(Instant::now() + SYNC_DEBOUNCE);
                            self.footer.toast = Some(Toast::error(format!("Save failed: {err:#}")));
                        }
                    }
                }
            }
        }
    }

    fn upsert_note(&mut self, note: Note) {
        if let Some(slot) = self.notes.iter_mut().find(|n| n.id == note.id) {
            *slot = note.clone();
        } else {
            self.notes.push(note.clone());
        }
        if let Some(slot) = self
            .stream
            .backend_search_notes
            .iter_mut()
            .find(|n| n.id == note.id)
        {
            *slot = note;
        }
    }

    // -----------------------------------------------------------------------
    // Paste Handling
    // -----------------------------------------------------------------------

    fn handle_paste(&mut self, text: &str) {
        if self.login_modal.open {
            self.login_modal.handle_paste(text);
            return;
        }
        if self.search_modal.open {
            self.search_modal.input.insert_str(text);
            return;
        }
        if self.stream.local_filter_active {
            self.stream.local_filter_input.insert_str(text);
            self.stream.local_filter_query = self.stream.local_filter_input.text();
            self.stream.cursor = 0;
            self.stream.scroll_y = 0;
            return;
        }
        if let Some(ref mut edit) = self.stream.inline_edit {
            edit.active_input_mut().insert_str(text);
        }
    }

    // -----------------------------------------------------------------------
    // Key Dispatch
    // -----------------------------------------------------------------------

    fn handle_key(&mut self, key: KeyEvent) {
        // 1. ExitModal first so a 2nd Ctrl-c confirms Quit via ExitModal::handle_key
        if self.exit_modal.open {
            match self.exit_modal.handle_key(key) {
                ExitAction::Quit => self.exit_requested = Some(AppExit::Quit),
                ExitAction::Restart => self.exit_requested = Some(AppExit::Restart),
                ExitAction::Cancel | ExitAction::None => {}
            }
            return;
        }

        // Ctrl-c cancels active inline edit if editing, otherwise opens ExitModal
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            if self.stream.inline_edit.is_some() && !self.discard_modal.open {
                let dirty = self
                    .stream
                    .inline_edit
                    .as_ref()
                    .is_some_and(InlineEdit::is_dirty);
                if dirty {
                    self.discard_modal
                        .open_with_message("Discard unsaved changes?");
                } else {
                    self.stream.inline_edit = None;
                }
                return;
            }
            self.exit_modal.open();
            return;
        }

        if self.help_modal.open {
            self.help_modal.handle_key(key);
            return;
        }

        if self.login_modal.open {
            match self.login_modal.handle_key(key) {
                KeepLoginAction::Submit { email, token } => {
                    self.spawn_login(email, token);
                }
                KeepLoginAction::OpenSetupUrl(url) => {
                    match open_url(&url, self.config.open_command.as_deref()) {
                        OpenUrlStatus::Opened { command } => {
                            self.footer.toast =
                                Some(Toast::info(format!("Opened EmbeddedSetup via {command}")));
                        }
                        OpenUrlStatus::Fallback { url, .. } => {
                            let _ = copy_to_clipboard(&url);
                            self.footer.toast = Some(Toast::warning(
                                "No browser opener; copied EmbeddedSetup URL to clipboard",
                            ));
                        }
                    }
                }
                KeepLoginAction::CopySetupUrl(url) => match copy_to_clipboard(&url) {
                    Ok(()) => {
                        self.footer.toast = Some(Toast::success("Copied EmbeddedSetup URL"));
                    }
                    Err(err) => {
                        self.footer.toast = Some(Toast::error(format!("Copy failed: {err}")));
                    }
                },
                KeepLoginAction::Close | KeepLoginAction::None => {}
            }
            return;
        }

        if self.discard_modal.open {
            match self.discard_modal.handle_key(key) {
                DiscardAction::Discard => {
                    self.stream.inline_edit = None;
                }
                DiscardAction::Cancel | DiscardAction::None => {}
            }
            return;
        }

        if self.delete_modal.open {
            match self.delete_modal.handle_key(key) {
                PermanentDeleteAction::Confirm(note_id) => {
                    self.execute_permanent_delete(note_id);
                }
                PermanentDeleteAction::Cancel | PermanentDeleteAction::None => {}
            }
            return;
        }

        if self.link_picker.open {
            match self.link_picker.handle_key(key) {
                LinkPickerAction::Open(url) => self.dispatch_cross_dash_url(&url, false),
                LinkPickerAction::OpenNewTab(url) => self.dispatch_cross_dash_url(&url, true),
                LinkPickerAction::OpenInBrowser(url) => self.open_link_in_browser(&url),
                LinkPickerAction::Copy(_) => {
                    self.footer.toast = Some(Toast::success("Copied link to clipboard"));
                }
                LinkPickerAction::Close | LinkPickerAction::None => {}
            }
            return;
        }

        if self.filter_menu.open {
            match self.filter_menu.handle_key(key) {
                FilterMenuAction::SelectTab(tab) => {
                    self.switch_tab(tab);
                }
                FilterMenuAction::OpenColorFilter => {
                    self.color_picker.open_for_filter(self.state.color_filter);
                }
                FilterMenuAction::ClearFilter => {
                    if self.clear_active_filters() {
                        self.footer.toast = Some(Toast::info("Cleared active filter"));
                    } else {
                        self.footer.toast = Some(Toast::info("No active filters"));
                    }
                }
                FilterMenuAction::Close | FilterMenuAction::None => {}
            }
            return;
        }

        if self.color_picker.open {
            match self.color_picker.handle_key(key) {
                ColorPickerAction::SetNoteColor { note_id, color } => {
                    self.apply_set_color(note_id, color);
                }
                ColorPickerAction::SetStreamFilter(filter) => {
                    self.state.color_filter = filter;
                    self.save_state();
                    self.stream.cursor = 0;
                    self.stream.scroll_y = 0;
                    let msg = match filter {
                        Some(c) => format!("Filtered by color: {}", c.label()),
                        None => "Cleared color filter".to_string(),
                    };
                    self.footer.toast = Some(Toast::info(msg));
                }
                ColorPickerAction::Cancel | ColorPickerAction::None => {}
            }
            return;
        }

        if self.search_modal.open {
            match self.search_modal.handle_key(key) {
                BackendSearchAction::Submit(query) => {
                    self.spawn_backend_search(query);
                }
                BackendSearchAction::Cancel | BackendSearchAction::None => {}
            }
            return;
        }

        // 2. Active inline local filter bar
        if self.stream.local_filter_active {
            match self.stream.local_filter_input.handle_key(key) {
                ViAction::Submit => {
                    self.stream.local_filter_query = self.stream.local_filter_input.text();
                    self.stream.local_filter_active = false;
                    self.stream.cursor = 0;
                    self.stream.scroll_y = 0;
                }
                ViAction::Escape => {
                    self.stream.local_filter_active = false;
                    self.stream.local_filter_input.clear();
                    self.stream.local_filter_query.clear();
                    self.stream.cursor = 0;
                    self.stream.scroll_y = 0;
                }
                ViAction::Handled => {
                    self.stream.local_filter_query = self.stream.local_filter_input.text();
                    self.stream.cursor = 0;
                    self.stream.scroll_y = 0;
                }
                ViAction::Ignored => {}
            }
            return;
        }

        // 3. Active in-place Vi editor
        if self.stream.inline_edit.is_some() {
            self.handle_inline_edit_key(key);
            return;
        }

        // 4. Global / Browse mode bindings
        self.handle_browse_key(key);
    }

    fn handle_inline_edit_key(&mut self, key: KeyEvent) {
        // C-↵ always commits immediately
        if dash_ui::terminal::is_submit_key(key) {
            self.commit_inline_edit();
            return;
        }

        // Special field-switching keys for NewNote
        if let Some(InlineEdit::NewNote {
            kind,
            field,
            title_input,
            content_input,
        }) = self.stream.inline_edit.as_mut()
        {
            match (*field, key.code) {
                (NewNoteField::Title, KeyCode::Tab) => {
                    *field = NewNoteField::Content;
                    content_input.set_mode(ViMode::Insert);
                    return;
                }
                (NewNoteField::Content, KeyCode::BackTab) => {
                    *field = NewNoteField::Title;
                    title_input.set_mode(ViMode::Insert);
                    return;
                }
                (NewNoteField::Title, KeyCode::Enter) => {
                    *field = NewNoteField::Content;
                    content_input.set_mode(ViMode::Insert);
                    return;
                }
                (NewNoteField::Content, KeyCode::Tab) if *kind == NoteKind::Checklist => {
                    *field = NewNoteField::Title;
                    title_input.set_mode(ViMode::Insert);
                    return;
                }
                _ => {}
            }
        }

        let action = match self.stream.inline_edit.as_mut() {
            Some(edit) => edit.active_input_mut().handle_key(key),
            None => return,
        };

        match action {
            ViAction::Submit => {
                // Single-line inputs submit on Enter
                let should_commit = matches!(
                    self.stream.inline_edit,
                    Some(
                        InlineEdit::NoteTitle { .. }
                            | InlineEdit::ChecklistItem { .. }
                            | InlineEdit::NewChecklistItem { .. }
                            | InlineEdit::NewNote {
                                kind: NoteKind::Checklist,
                                field: NewNoteField::Content,
                                ..
                            }
                    )
                );
                if should_commit {
                    self.commit_inline_edit();
                }
            }
            ViAction::Escape => {
                let dirty = self
                    .stream
                    .inline_edit
                    .as_ref()
                    .is_some_and(InlineEdit::is_dirty);
                if dirty {
                    self.discard_modal
                        .open_with_message("Discard unsaved changes?");
                } else {
                    self.stream.inline_edit = None;
                }
            }
            ViAction::Handled | ViAction::Ignored => {}
        }
    }

    fn commit_inline_edit(&mut self) {
        let Some(edit) = self.stream.inline_edit.take() else {
            return;
        };

        match edit {
            InlineEdit::NoteTitle {
                note_id,
                original,
                input,
            } => {
                let new_title = input.text().trim().to_string();
                if new_title == original {
                    return;
                }
                let rollback = self.find_note(&note_id).cloned();
                if let Some(note) = self.find_note_mut(&note_id) {
                    note.title = new_title.clone();
                    note.updated_at = Utc::now();
                }
                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some("Updated title".to_string()),
                    move |b| async move {
                        b.update(
                            &nid,
                            UpdateNoteRequest {
                                title: Some(new_title),
                                body: None,
                                labels: None,
                            },
                        )
                        .await
                        .map(Some)
                    },
                );
            }
            InlineEdit::NoteBody {
                note_id,
                original,
                input,
            } => {
                let new_body = input.text();
                if new_body == original {
                    return;
                }
                let rollback = self.find_note(&note_id).cloned();
                if let Some(note) = self.find_note_mut(&note_id) {
                    note.body = new_body.clone();
                    note.updated_at = Utc::now();
                }
                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some("Updated note".to_string()),
                    move |b| async move {
                        b.update(
                            &nid,
                            UpdateNoteRequest {
                                title: None,
                                body: Some(new_body),
                                labels: None,
                            },
                        )
                        .await
                        .map(Some)
                    },
                );
            }
            InlineEdit::ChecklistItem {
                note_id,
                item_id,
                original,
                input,
            } => {
                let new_text = input.text().trim().to_string();
                if new_text.is_empty() || new_text == original {
                    return;
                }
                let rollback = self.find_note(&note_id).cloned();
                if let Some(note) = self.find_note_mut(&note_id) {
                    if let Some(it) = note.items.iter_mut().find(|it| it.id == item_id) {
                        it.text = new_text.clone();
                    }
                    note.updated_at = Utc::now();
                }
                let nid = note_id.clone();
                let iid = item_id.clone();
                self.enqueue_note_mutation(note_id, rollback, None, move |b| async move {
                    b.update_item(&nid, &iid, &new_text).await.map(Some)
                });
            }
            InlineEdit::NewChecklistItem {
                note_id,
                insert_index,
                input,
            } => {
                let text = input.text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                let rollback = self.find_note(&note_id).cloned();
                let temp_item_id = self.next_temp_id("item");
                if let Some(note) = self.find_note_mut(&note_id) {
                    let pos = insert_index.min(note.items.len());
                    note.items.insert(
                        pos,
                        ChecklistItem {
                            id: temp_item_id.clone(),
                            text: text.clone(),
                            checked: false,
                        },
                    );
                    note.updated_at = Utc::now();
                }
                self.focus_stop_target(&note_id, Some(&temp_item_id));
                self.publish_badges(false);

                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some("Added item".to_string()),
                    move |b| async move {
                        b.add_item(&nid, &text, false, Some(insert_index))
                            .await
                            .map(Some)
                    },
                );
            }
            InlineEdit::NewNote {
                kind,
                title_input,
                content_input,
                ..
            } => {
                let title = title_input.text().trim().to_string();
                let content = content_input.text();
                if title.is_empty() && content.trim().is_empty() {
                    return;
                }

                let (body, items_req, items_opt) = match kind {
                    NoteKind::Note => (content, Vec::new(), Vec::new()),
                    NoteKind::Checklist => {
                        let first = content.trim().to_string();
                        if first.is_empty() {
                            (String::new(), Vec::new(), Vec::new())
                        } else {
                            let item = ChecklistItem {
                                id: self.next_temp_id("item"),
                                text: first.clone(),
                                checked: false,
                            };
                            (String::new(), vec![(first, false)], vec![item])
                        }
                    }
                };

                let pinned = self.state.active_tab == NoteTab::Pinned;
                let color = self.state.color_filter.unwrap_or(NoteColor::Default);
                let temp_id = self.next_temp_id("note");
                let now = Utc::now();

                let optimistic = Note {
                    id: temp_id.clone(),
                    title: title.clone(),
                    kind,
                    body: body.clone(),
                    items: items_opt,
                    pinned,
                    archived: false,
                    trashed: false,
                    color,
                    labels: Vec::new(),
                    attachments: Vec::new(),
                    created_at: now,
                    updated_at: now,
                };
                self.notes.push(optimistic);
                if self.state.active_tab == NoteTab::Archive
                    || self.state.active_tab == NoteTab::Trash
                {
                    self.state.active_tab = NoteTab::All;
                    self.save_state();
                }
                self.focus_stop_target(&temp_id, None);
                self.publish_badges(false);

                let req = CreateNoteRequest {
                    title,
                    kind,
                    body,
                    items: items_req,
                    pinned,
                    color,
                    labels: Vec::new(),
                };
                self.in_flight_mutations += 1;
                let backend = Arc::clone(&self.backend);
                let tx = self.event_tx.clone();
                tokio::spawn(async move {
                    let result = backend.create(req).await;
                    let _ = tx.send(AppEvent::NoteCreated { temp_id, result });
                });
            }
        }
    }

    fn handle_browse_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // Control / Alt modified bindings first
        if ctrl {
            match key.code {
                KeyCode::Char('d') => {
                    let step = (self.stream.last_viewport_height / 2).max(3);
                    self.move_cursor_by(step as isize);
                    return;
                }
                KeyCode::Char('u') => {
                    let step = (self.stream.last_viewport_height / 2).max(3);
                    self.move_cursor_by(-(step as isize));
                    return;
                }
                KeyCode::Char('j') => {
                    self.reorder_focused_item(1);
                    return;
                }
                KeyCode::Char('k') => {
                    self.reorder_focused_item(-1);
                    return;
                }
                KeyCode::Char('v') => {
                    self.edit_focused_in_external_editor();
                    return;
                }
                _ => {}
            }
        }

        if alt {
            match key.code {
                KeyCode::Char('j') => {
                    self.reorder_focused_item(1);
                    return;
                }
                KeyCode::Char('k') => {
                    self.reorder_focused_item(-1);
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            // Help modal
            KeyCode::Char('?') => {
                self.help_modal.toggle();
            }

            // Tab switching: 1-5, h/l/Left/Right, Tab, Shift-Tab
            KeyCode::Char(c @ '1'..='5') => {
                let idx = (c as usize) - ('1' as usize);
                self.switch_tab(NoteTab::from_index(idx));
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.switch_tab(self.state.active_tab.prev());
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.switch_tab(self.state.active_tab.next());
            }
            KeyCode::Tab => {
                self.switch_tab(self.state.active_tab.next());
            }
            KeyCode::BackTab => {
                self.switch_tab(self.state.active_tab.prev());
            }

            // Navigation
            KeyCode::Char('j') | KeyCode::Down => self.move_cursor_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_cursor_by(-1),
            KeyCode::Char('J') => self.jump_note(1),
            KeyCode::Char('K') => self.jump_note(-1),
            KeyCode::Char('g') => {
                self.stream.cursor = 0;
                self.stream.scroll_y = 0;
            }
            KeyCode::Char('G') => {
                let len = self.current_stops().len();
                if len > 0 {
                    self.stream.cursor = len - 1;
                }
            }
            KeyCode::Char('z') => self.toggle_fold_focused(),
            KeyCode::Char('Z') => self.toggle_fold_all(),

            // Checklists
            KeyCode::Char(' ') | KeyCode::Char('x') => self.toggle_focused_item_checked(),
            KeyCode::Char('H') => {
                self.state.hide_completed = !self.state.hide_completed;
                self.save_state();
                self.clamp_cursor();
                self.footer.toast = Some(Toast::info(if self.state.hide_completed {
                    "Hiding completed items"
                } else {
                    "Showing completed items"
                }));
            }
            KeyCode::Char(']') => self.reorder_focused_item(1),
            KeyCode::Char('[') => self.reorder_focused_item(-1),
            KeyCode::Char('d') => self.remove_focused_item(),

            // In-place editing & creation
            KeyCode::Enter | KeyCode::Char('e') => self.start_edit_focused(),
            KeyCode::Char('t') => self.start_edit_title(),
            KeyCode::Char('o') => self.start_insert_item_or_line(true),
            KeyCode::Char('I') => self.start_insert_item_or_line(false),
            KeyCode::Char('n') => self.start_new_note(NoteKind::Note),
            KeyCode::Char('N') => self.start_new_note(NoteKind::Checklist),

            // External $EDITOR
            KeyCode::Char('v') => self.edit_focused_in_external_editor(),

            // Organize
            KeyCode::Char('p') => self.toggle_pin_focused(),
            KeyCode::Char('c') => self.open_color_picker_for_note(),
            KeyCode::Char('f') => self
                .filter_menu
                .open_with(self.state.active_tab, self.state.color_filter),
            KeyCode::Char('a') => self.toggle_archive_focused(),
            KeyCode::Char('D') => self.trash_or_delete_focused(),
            KeyCode::Char('u') => self.perform_undo_or_restore(),

            // Tools
            KeyCode::Char('O') => self.open_link_picker(),
            KeyCode::Char('y') => self.copy_focused_item_or_body(),
            KeyCode::Char('Y') => self.copy_focused_markdown(),
            KeyCode::Char('/') => {
                self.stream.local_filter_active = true;
                self.stream
                    .local_filter_input
                    .set_text(&self.stream.local_filter_query);
                self.stream.local_filter_input.set_mode(ViMode::Insert);
                let _ = self
                    .stream
                    .local_filter_input
                    .handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
            }
            KeyCode::Char('S') => {
                let initial = self.stream.backend_search_query.as_deref().unwrap_or("");
                self.search_modal.open_with(initial);
            }
            KeyCode::Char('R') => {
                self.spawn_sync(true);
                if !self.cli_unconfigured {
                    self.footer.toast = Some(Toast::info("Syncing notes..."));
                }
            }
            KeyCode::Char('L') => {
                if self.cli_unconfigured {
                    self.footer.toast = Some(Toast::warning(format!(
                        "Configure [cli] command in {}",
                        self.config_path.display()
                    )));
                } else {
                    self.login_modal
                        .open_with_email(self.authenticated_email.as_deref());
                }
            }

            // Esc: clear active filter/search first, otherwise open ExitModal
            KeyCode::Esc => {
                if self.clear_active_filters() {
                    self.footer.toast = Some(Toast::info("Cleared active filter"));
                } else {
                    self.exit_modal.open();
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Action Implementations
    // -----------------------------------------------------------------------

    fn switch_tab(&mut self, tab: NoteTab) {
        if self.state.active_tab == tab && self.stream.backend_search_query.is_none() {
            return;
        }
        self.state.active_tab = tab;
        self.stream.backend_search_query = None;
        self.stream.backend_search_notes.clear();
        self.stream.cursor = 0;
        self.stream.scroll_y = 0;
        self.save_state();
    }

    fn clear_active_filters(&mut self) -> bool {
        let mut cleared = false;
        if !self.stream.local_filter_query.is_empty() {
            self.stream.local_filter_query.clear();
            self.stream.local_filter_input.clear();
            cleared = true;
        }
        if self.stream.backend_search_query.is_some() {
            self.stream.backend_search_query = None;
            self.stream.backend_search_notes.clear();
            cleared = true;
        }
        if self.state.color_filter.is_some() {
            self.state.color_filter = None;
            self.save_state();
            cleared = true;
        }
        if cleared {
            self.stream.cursor = 0;
            self.stream.scroll_y = 0;
        }
        cleared
    }

    fn move_cursor_by(&mut self, delta: isize) {
        let len = self.current_stops().len();
        if len == 0 {
            self.stream.cursor = 0;
            return;
        }
        let next = (self.stream.cursor as isize + delta).clamp(0, (len - 1) as isize) as usize;
        self.stream.cursor = next;
    }

    fn jump_note(&mut self, dir: isize) {
        let stops = self.current_stops();
        if stops.is_empty() {
            return;
        }
        let cur = self.stream.cursor.min(stops.len() - 1);
        let cur_note = &stops[cur].note_id;

        if dir > 0 {
            if let Some(pos) = stops[cur + 1..].iter().position(|s| &s.note_id != cur_note) {
                self.stream.cursor = cur + 1 + pos;
            }
        } else if dir < 0 {
            // Find first stop of the previous distinct note
            if let Some(prev_end) = stops[..cur].iter().rposition(|s| &s.note_id != cur_note) {
                let target_note = &stops[prev_end].note_id;
                let first_of_target = stops[..=prev_end]
                    .iter()
                    .position(|s| &s.note_id == target_note)
                    .unwrap_or(prev_end);
                self.stream.cursor = first_of_target;
            } else {
                self.stream.cursor = 0;
            }
        }
    }

    fn toggle_fold_focused(&mut self) {
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let note_id = stop.note_id;
        self.state.toggle_fold(&note_id);
        self.save_state();
        self.focus_stop_target(&note_id, None);
    }

    fn toggle_fold_all(&mut self) {
        let vis_ids: Vec<String> = self
            .visible_notes()
            .into_iter()
            .map(|n| n.id.clone())
            .collect();
        if vis_ids.is_empty() {
            return;
        }
        let any_unfolded = vis_ids.iter().any(|id| !self.state.is_folded(id));
        if any_unfolded {
            for id in vis_ids {
                self.state.fold(&id);
            }
        } else {
            for id in vis_ids {
                self.state.unfold(&id);
            }
        }
        self.save_state();
        self.clamp_cursor();
    }

    fn toggle_focused_item_checked(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(item_id) = stop.item_id else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id).cloned() else {
            return;
        };
        if note.kind != NoteKind::Checklist {
            return;
        }
        let Some(cur_item) = note.items.iter().find(|it| it.id == item_id) else {
            return;
        };
        let new_checked = !cur_item.checked;
        let rollback = Some(note);

        if let Some(n) = self.find_note_mut(&stop.note_id) {
            if let Some(it) = n.items.iter_mut().find(|it| it.id == item_id) {
                it.checked = new_checked;
            }
            n.updated_at = Utc::now();
        }
        self.clamp_cursor();
        self.publish_badges(false);

        let nid = stop.note_id.clone();
        let updates = vec![(item_id, new_checked)];
        self.enqueue_note_mutation(stop.note_id, rollback, None, move |b| async move {
            b.set_items_checked(&nid, &updates).await.map(Some)
        });
    }

    fn reorder_focused_item(&mut self, delta: isize) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(item_id) = stop.item_id else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id).cloned() else {
            return;
        };
        if note.kind != NoteKind::Checklist || note.items.len() < 2 {
            return;
        }

        // Use `visible_item_indices` so reordering follows the exact unchecked-first display order
        let vis_indices = note.visible_item_indices(self.state.hide_completed);

        let Some(vis_pos) = vis_indices
            .iter()
            .position(|&orig_i| note.items[orig_i].id == item_id)
        else {
            return;
        };
        let target_vis_pos = vis_pos as isize + delta;
        if target_vis_pos < 0 || target_vis_pos >= vis_indices.len() as isize {
            return;
        }
        let from_idx = vis_indices[vis_pos];
        let to_idx = vis_indices[target_vis_pos as usize];
        // Do not cross between unchecked and checked groups (they are always partitioned visually)
        if note.items[from_idx].checked != note.items[to_idx].checked {
            return;
        }

        let rollback = Some(note.clone());
        let mut new_items = note.items;
        let moved = new_items.remove(from_idx);
        new_items.insert(to_idx, moved);
        let new_order: Vec<String> = new_items.iter().map(|it| it.id.clone()).collect();

        if let Some(n) = self.find_note_mut(&stop.note_id) {
            n.items = new_items;
            n.updated_at = Utc::now();
        }
        self.focus_stop_target(&stop.note_id, Some(&item_id));

        let nid = stop.note_id.clone();
        self.enqueue_note_mutation(stop.note_id, rollback, None, move |b| async move {
            b.reorder_items(&nid, &new_order).await.map(Some)
        });
    }

    fn remove_focused_item(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(item_id) = stop.item_id else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id).cloned() else {
            return;
        };
        if note.kind != NoteKind::Checklist {
            return;
        }
        let Some(idx) = note.items.iter().position(|it| it.id == item_id) else {
            return;
        };
        let removed = note.items[idx].clone();
        let rollback = Some(note);

        self.undo_stack.push(UndoEntry::RemovedChecklistItem {
            note_id: stop.note_id.clone(),
            text: removed.text,
            checked: removed.checked,
            index: idx,
        });

        if let Some(n) = self.find_note_mut(&stop.note_id) {
            n.items.retain(|it| it.id != item_id);
            n.updated_at = Utc::now();
        }
        self.clamp_cursor();
        self.publish_badges(false);

        let nid = stop.note_id.clone();
        self.enqueue_note_mutation(
            stop.note_id,
            rollback,
            Some("Removed item (u to undo)".to_string()),
            move |b| async move { b.remove_item(&nid, &item_id).await.map(Some) },
        );
    }

    fn start_edit_focused(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id).cloned() else {
            return;
        };

        // Unfold automatically if folded
        if self.state.unfold(&note.id) {
            self.save_state();
        }

        match note.kind {
            NoteKind::Note => {
                let clean_body = unescape_keep_markdown(&note.body);
                let mut input = ViInput::new(true, ViMode::Insert);
                input.set_text(&clean_body);
                input.set_mode(ViMode::Insert);
                self.stream.inline_edit = Some(InlineEdit::NoteBody {
                    note_id: note.id,
                    original: clean_body,
                    input,
                });
            }
            NoteKind::Checklist => {
                if let Some(item_id) = stop.item_id {
                    if let Some(item) = note.items.iter().find(|it| it.id == item_id) {
                        let clean_text = unescape_keep_markdown(&item.text);
                        let mut input = ViInput::single_line();
                        input.set_text(&clean_text);
                        input.set_mode(ViMode::Insert);
                        let _ = input.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
                        self.stream.inline_edit = Some(InlineEdit::ChecklistItem {
                            note_id: note.id,
                            item_id,
                            original: clean_text,
                            input,
                        });
                        return;
                    }
                }
                // Empty checklist or all items hidden -> start inserting a new item
                self.start_insert_item_or_line(true);
            }
        }
    }

    fn start_edit_title(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(note) = self.focused_note().cloned() else {
            return;
        };
        if self.state.unfold(&note.id) {
            self.save_state();
        }
        let clean_title = unescape_keep_markdown(&note.title);
        let mut input = ViInput::single_line().with_placeholder("Note title...");
        input.set_text(&clean_title);
        input.set_mode(ViMode::Insert);
        let _ = input.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        self.stream.inline_edit = Some(InlineEdit::NoteTitle {
            note_id: note.id,
            original: clean_title,
            input,
        });
    }

    fn start_insert_item_or_line(&mut self, below: bool) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id).cloned() else {
            return;
        };
        if self.state.unfold(&note.id) {
            self.save_state();
        }

        match note.kind {
            NoteKind::Checklist => {
                let insert_index = if let Some(ref iid) = stop.item_id {
                    if let Some(pos) = note.items.iter().position(|it| &it.id == iid) {
                        if below {
                            pos + 1
                        } else {
                            pos
                        }
                    } else if below {
                        note.items.len()
                    } else {
                        0
                    }
                } else if below {
                    note.items.len()
                } else {
                    0
                };
                let input = ViInput::single_line().with_placeholder("New checklist item...");
                self.stream.inline_edit = Some(InlineEdit::NewChecklistItem {
                    note_id: note.id,
                    insert_index,
                    input,
                });
            }
            NoteKind::Note => {
                let clean_body = unescape_keep_markdown(&note.body);
                let mut input = ViInput::new(true, ViMode::Insert);
                let new_text = if clean_body.is_empty() {
                    String::new()
                } else if below {
                    format!("{clean_body}\n")
                } else {
                    format!("\n{clean_body}")
                };
                input.set_text(&new_text);
                if below && !clean_body.is_empty() {
                    // Move cursor to the newly added last line
                    let line_count = input.lines().len();
                    for _ in 1..line_count {
                        let _ = input.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                    }
                }
                input.set_mode(ViMode::Insert);
                self.stream.inline_edit = Some(InlineEdit::NoteBody {
                    note_id: note.id,
                    original: clean_body,
                    input,
                });
            }
        }
    }

    fn start_new_note(&mut self, kind: NoteKind) {
        if self.state.active_tab == NoteTab::Trash {
            self.switch_tab(NoteTab::All);
        }
        let title_input = ViInput::single_line().with_placeholder("Title...");
        let content_input = match kind {
            NoteKind::Note => ViInput::new(true, ViMode::Insert).with_placeholder("Write note..."),
            NoteKind::Checklist => ViInput::single_line().with_placeholder("First item..."),
        };
        self.stream.scroll_y = 0;
        self.stream.inline_edit = Some(InlineEdit::NewNote {
            kind,
            field: NewNoteField::Title,
            title_input,
            content_input,
        });
    }

    fn edit_focused_in_external_editor(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(original) = self.focused_note().cloned() else {
            return;
        };

        // Unescape Keep Markdown punctuation before exporting & diffing so drafts are clean
        let mut clean_baseline = original.clone();
        clean_baseline.title = unescape_keep_markdown(&clean_baseline.title);
        clean_baseline.body = unescape_keep_markdown(&clean_baseline.body);
        for item in &mut clean_baseline.items {
            item.text = unescape_keep_markdown(&item.text);
        }

        let exported = export_note_to_markdown(&clean_baseline);
        let suffix: u64 = rand::thread_rng().gen();
        let tmp_path =
            std::env::temp_dir().join(format!("keep-dash-{}-{suffix:016x}.md", original.id));

        if let Err(err) = fs::write(&tmp_path, &exported) {
            self.footer.toast = Some(Toast::error(format!("Temp file error: {err}")));
            return;
        }

        let editor_cmd = self.config.effective_editor();
        let editor_res = run_external_editor(&tmp_path, Some(&editor_cmd));
        self.needs_full_redraw = true;
        self.last_cursor_mode = None;

        let edited_raw = fs::read_to_string(&tmp_path);
        let _ = fs::remove_file(&tmp_path);

        if let Err(err) = editor_res {
            self.footer.toast = Some(Toast::error(format!("Editor error: {err:#}")));
            return;
        }

        let Ok(edited_raw) = edited_raw else {
            self.footer.toast = Some(Toast::error("Failed to read edited Markdown"));
            return;
        };

        let edited = parse_edited_markdown(&edited_raw, original.kind);
        let note_id = original.id.clone();

        match original.kind {
            NoteKind::Note => {
                if edited.title == clean_baseline.title && edited.body == clean_baseline.body {
                    self.footer.toast = Some(Toast::info("No changes"));
                    return;
                }
                let rollback = Some(original);
                if let Some(n) = self.find_note_mut(&note_id) {
                    n.title = edited.title.clone();
                    n.body = edited.body.clone();
                    n.updated_at = Utc::now();
                }
                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some("Saved from editor".to_string()),
                    move |b| async move {
                        b.update(
                            &nid,
                            UpdateNoteRequest {
                                title: Some(edited.title),
                                body: Some(edited.body),
                                labels: None,
                            },
                        )
                        .await
                        .map(Some)
                    },
                );
            }
            NoteKind::Checklist => {
                let steps = diff_checklist(&clean_baseline, &edited);
                if steps.is_empty() {
                    self.footer.toast = Some(Toast::info("No changes"));
                    return;
                }
                let rollback = Some(original);
                let opt_items: Vec<ChecklistItem> = edited
                    .items
                    .iter()
                    .enumerate()
                    .map(|(idx, (text, checked))| ChecklistItem {
                        id: clean_baseline
                            .items
                            .iter()
                            .find(|it| it.text == *text)
                            .map(|it| it.id.clone())
                            .unwrap_or_else(|| format!("__ed_{idx}")),
                        text: text.clone(),
                        checked: *checked,
                    })
                    .collect();

                if let Some(n) = self.find_note_mut(&note_id) {
                    n.title = edited.title.clone();
                    n.items = opt_items;
                    n.updated_at = Utc::now();
                }
                self.clamp_cursor();
                self.publish_badges(false);

                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some(format!("Synced {} checklist change(s)", steps.len())),
                    move |b| async move { b.apply_checklist_steps(&nid, &steps).await.map(Some) },
                );
            }
        }
    }

    fn toggle_pin_focused(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(note) = self.focused_note().cloned() else {
            return;
        };
        let new_pinned = !note.pinned;
        let note_id = note.id.clone();
        let rollback = Some(note);

        if let Some(n) = self.find_note_mut(&note_id) {
            n.pinned = new_pinned;
            n.updated_at = Utc::now();
        }
        self.focus_stop_target(&note_id, None);
        self.publish_badges(false);

        let nid = note_id.clone();
        let toast = if new_pinned {
            "Pinned note"
        } else {
            "Unpinned note"
        };
        self.enqueue_note_mutation(
            note_id,
            rollback,
            Some(toast.to_string()),
            move |b| async move {
                if new_pinned {
                    b.pin(&nid).await.map(Some)
                } else {
                    b.unpin(&nid).await.map(Some)
                }
            },
        );
    }

    fn open_color_picker_for_note(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(note) = self.focused_note() else {
            return;
        };
        self.color_picker.open_for_note(note.id.clone(), note.color);
    }

    fn apply_set_color(&mut self, note_id: String, color: NoteColor) {
        let Some(note) = self.find_note(&note_id).cloned() else {
            return;
        };
        if note.color == color {
            return;
        }
        let rollback = Some(note);
        if let Some(n) = self.find_note_mut(&note_id) {
            n.color = color;
            n.updated_at = Utc::now();
        }
        self.clamp_cursor();

        let nid = note_id.clone();
        self.enqueue_note_mutation(
            note_id,
            rollback,
            Some(format!("Color set to {}", color.label())),
            move |b| async move { b.set_color(&nid, color).await.map(Some) },
        );
    }

    fn toggle_archive_focused(&mut self) {
        if self.state.active_tab == NoteTab::Trash {
            return;
        }
        let Some(note) = self.focused_note().cloned() else {
            return;
        };
        let new_archived = !note.archived;
        let note_id = note.id.clone();
        let rollback = Some(note);

        if let Some(n) = self.find_note_mut(&note_id) {
            n.archived = new_archived;
            n.updated_at = Utc::now();
        }
        self.clamp_cursor();
        self.publish_badges(false);

        let nid = note_id.clone();
        let toast = if new_archived {
            "Archived note"
        } else {
            "Unarchived note"
        };
        self.enqueue_note_mutation(
            note_id,
            rollback,
            Some(toast.to_string()),
            move |b| async move {
                if new_archived {
                    b.archive(&nid).await.map(Some)
                } else {
                    b.unarchive(&nid).await.map(Some)
                }
            },
        );
    }

    fn trash_or_delete_focused(&mut self) {
        let Some(note) = self.focused_note().cloned() else {
            return;
        };
        if self.state.active_tab == NoteTab::Trash || note.trashed {
            self.delete_modal
                .open_for(note.id.clone(), note.title.clone());
            return;
        }

        let note_id = note.id.clone();
        let title = note.title.clone();
        let rollback = Some(note);

        self.undo_stack.push(UndoEntry::TrashedNote {
            note_id: note_id.clone(),
            title,
        });

        if let Some(n) = self.find_note_mut(&note_id) {
            n.trashed = true;
            n.updated_at = Utc::now();
        }
        self.clamp_cursor();
        self.publish_badges(false);

        let nid = note_id.clone();
        self.enqueue_note_mutation(
            note_id,
            rollback,
            Some("Moved to Trash (u to undo)".to_string()),
            move |b| async move { b.trash(&nid).await.map(Some) },
        );
    }

    fn execute_permanent_delete(&mut self, note_id: String) {
        let rollback = self.find_note(&note_id).cloned();
        self.notes.retain(|n| n.id != note_id);
        self.stream.backend_search_notes.retain(|n| n.id != note_id);
        self.undo_stack.retain(|entry| match entry {
            UndoEntry::TrashedNote { note_id: id, .. }
            | UndoEntry::RemovedChecklistItem { note_id: id, .. } => id != &note_id,
        });
        self.clamp_cursor();
        self.publish_badges(false);

        let nid = note_id.clone();
        self.enqueue_note_mutation(
            note_id,
            rollback,
            Some("Permanently deleted note".to_string()),
            move |b| async move {
                b.delete(&nid).await?;
                Ok(None)
            },
        );
    }

    fn perform_undo_or_restore(&mut self) {
        // When focused on a note in the Trash tab, restore it directly via backend.untrash
        if self.state.active_tab == NoteTab::Trash {
            if let Some(note) = self.focused_note().cloned() {
                if note.trashed {
                    let note_id = note.id.clone();
                    let rollback = Some(note);
                    self.undo_stack.retain(|e| {
                        !matches!(e, UndoEntry::TrashedNote { note_id: id, .. } if id == &note_id)
                    });
                    if let Some(n) = self.find_note_mut(&note_id) {
                        n.trashed = false;
                        n.updated_at = Utc::now();
                    }
                    self.clamp_cursor();
                    self.publish_badges(false);

                    let nid = note_id.clone();
                    self.enqueue_note_mutation(
                        note_id,
                        rollback,
                        Some("Restored note from Trash".to_string()),
                        move |b| async move { b.untrash(&nid).await.map(Some) },
                    );
                    return;
                }
            }
        }

        let Some(entry) = self.undo_stack.pop() else {
            self.footer.toast = Some(Toast::info("Nothing to undo"));
            return;
        };

        match entry {
            UndoEntry::TrashedNote { note_id, .. } => {
                let rollback = self.find_note(&note_id).cloned();
                if let Some(n) = self.find_note_mut(&note_id) {
                    n.trashed = false;
                    n.updated_at = Utc::now();
                }
                self.focus_stop_target(&note_id, None);
                self.publish_badges(false);

                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some("Restored note".to_string()),
                    move |b| async move { b.untrash(&nid).await.map(Some) },
                );
            }
            UndoEntry::RemovedChecklistItem {
                note_id,
                text,
                checked,
                index,
            } => {
                let rollback = self.find_note(&note_id).cloned();
                let temp_item_id = self.next_temp_id("item");
                if let Some(n) = self.find_note_mut(&note_id) {
                    let pos = index.min(n.items.len());
                    n.items.insert(
                        pos,
                        ChecklistItem {
                            id: temp_item_id.clone(),
                            text: text.clone(),
                            checked,
                        },
                    );
                    n.updated_at = Utc::now();
                }
                self.focus_stop_target(&note_id, Some(&temp_item_id));
                self.publish_badges(false);

                let nid = note_id.clone();
                self.enqueue_note_mutation(
                    note_id,
                    rollback,
                    Some("Restored checklist item".to_string()),
                    move |b| async move {
                        b.add_item(&nid, &text, checked, Some(index))
                            .await
                            .map(Some)
                    },
                );
            }
        }
    }

    fn open_link_in_browser(&mut self, url: &str) {
        match open_url(url, self.config.open_command.as_deref()) {
            OpenUrlStatus::Opened { command } => {
                self.footer.toast = Some(Toast::info(format!("Opened link via {command}")));
            }
            OpenUrlStatus::Fallback { url, .. } => {
                let _ = copy_to_clipboard(&url);
                self.footer.toast =
                    Some(Toast::warning("No browser opener; copied URL to clipboard"));
            }
        }
    }

    fn dispatch_cross_dash_url(&mut self, url: &str, new_tab: bool) {
        let target = classify_cross_dash_url(url);
        let Some((bin_name, tab_title, args)) = build_target_args(&target, None) else {
            self.open_link_in_browser(url);
            return;
        };
        let Some(bin) = resolve_sibling_binary(bin_name) else {
            self.open_link_in_browser(url);
            return;
        };

        if new_tab && spawn_in_kmux_tab(tab_title, &bin, &args) {
            self.footer.toast = Some(Toast::success(format!(
                "Opened in new kmux tab ({bin_name})"
            )));
            return;
        }

        let _ = restore_terminal();
        let status_res = std::process::Command::new(&bin).args(&args).status();
        let _ = enter_terminal();
        self.init_terminal_pin();
        self.publish_badges(true);
        self.needs_full_redraw = true;

        match status_res {
            Ok(st) if st.success() => {
                self.footer.toast = Some(Toast::info(format!("Returned from {bin_name}")));
            }
            Ok(st) => {
                self.footer.toast = Some(Toast::warning(format!(
                    "{bin_name} exited with status {st}"
                )));
            }
            Err(_) => {
                self.open_link_in_browser(url);
            }
        }
    }

    fn open_link_picker(&mut self) {
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id) else {
            return;
        };

        // Gather text prioritizing the focused checklist item first, then the rest of the note
        let mut combined = String::new();
        if let Some(ref iid) = stop.item_id {
            if let Some(item) = note.items.iter().find(|it| &it.id == iid) {
                combined.push_str(&item.text);
                combined.push('\n');
            }
        }
        combined.push_str(&note.title);
        combined.push('\n');
        combined.push_str(&note.body);
        for item in &note.items {
            combined.push('\n');
            combined.push_str(&item.text);
        }

        let links = LinkPickerModal::extract_links(&combined, &[]);
        if links.is_empty() {
            self.footer.toast = Some(Toast::info("No links in focused note"));
        } else {
            self.link_picker.open_with_links(links);
        }
    }

    fn copy_focused_item_or_body(&mut self) {
        let Some(stop) = self.focused_stop() else {
            return;
        };
        let Some(note) = self.find_note(&stop.note_id) else {
            return;
        };

        let (payload, label) = if let Some(ref iid) = stop.item_id {
            if let Some(item) = note.items.iter().find(|it| &it.id == iid) {
                (item.text.clone(), "Copied checklist item")
            } else {
                return;
            }
        } else if !note.body.is_empty() {
            (note.body.clone(), "Copied note body")
        } else {
            (note.title.clone(), "Copied note title")
        };

        match copy_to_clipboard(&payload) {
            Ok(()) => self.footer.toast = Some(Toast::success(label)),
            Err(err) => self.footer.toast = Some(Toast::error(format!("Copy failed: {err}"))),
        }
    }

    fn copy_focused_markdown(&mut self) {
        let Some(note) = self.focused_note() else {
            return;
        };
        let md = export_note_to_markdown(note);
        match copy_to_clipboard(&md) {
            Ok(()) => self.footer.toast = Some(Toast::success("Copied note Markdown")),
            Err(err) => self.footer.toast = Some(Toast::error(format!("Copy failed: {err}"))),
        }
    }

    fn next_temp_id(&mut self, prefix: &str) -> String {
        let seq = self.next_temp_seq;
        self.next_temp_seq = self.next_temp_seq.wrapping_add(1);
        format!("__tmp_{prefix}_{seq}")
    }
}

/// Cleanly restore terminal and clear OSC 1337 / `kmux` badges based on exit kind.
///
/// On [`AppExit::Restart`], preserves `pin_icon` and `tab_name` so the pinned tab pill does not
/// flicker unpinned across exit-code-75 restarts. On [`AppExit::Quit`], clears all badges,
/// `pin_icon`, and window title cleanly.
pub fn cleanup_terminal_on_exit(exit: AppExit) {
    let mut stdout = io::stdout();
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
    fn format_window_title_matches_pinned_tab_protocol() {
        assert_eq!(format_window_title(0), "keep-dash");
        assert_eq!(format_window_title(1), "keep-dash·1");
        assert_eq!(format_window_title(12), "keep-dash·12");
        assert_eq!(PIN_ICON_LIGHTBULB, "\u{f0335}");
        assert_eq!(exit_code_for(AppExit::Quit), 0);
        assert_eq!(exit_code_for(AppExit::Restart), EXIT_CODE_RESTART);
        assert_eq!(EXIT_CODE_RESTART, 75);
    }

    #[test]
    fn browse_mode_h_l_and_arrow_keys_switch_tabs() {
        let dir = std::env::temp_dir().join(format!(
            "keep_dash_app_tab_test_{}_{}",
            std::process::id(),
            rand::thread_rng().gen::<u32>()
        ));
        let paths = AppPaths::from_roots(dir.join("cfg"), dir.join("data"));
        let config = Config::default(); // cli_unconfigured == true, so no tokio runtime needed
        let backend = build_backend(&config);
        let mut app = App::with_backend(
            config,
            paths.config_file.clone(),
            paths,
            AppState::default(),
            backend,
            None,
            60,
        )
        .unwrap();

        assert_eq!(app.state.active_tab, NoteTab::All);

        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(app.state.active_tab, NoteTab::Pinned);

        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.state.active_tab, NoteTab::Lists);

        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.state.active_tab, NoteTab::Pinned);

        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.state.active_tab, NoteTab::All);

        // Wraps backwards to Trash
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.state.active_tab, NoteTab::Trash);

        let _ = fs::remove_dir_all(&dir);
    }
}
