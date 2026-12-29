//! Main async application controller, event loop, background workers, and Kitty graphics lifecycle.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use dash_auth::{
    expand_tilde, save_client_credentials_from_json, save_client_credentials_from_pair,
    start_login_session, ClientCredentials, TokenManager, SCOPE_DRIVE,
};
use dash_ui::ai::{
    discover_live_agy_panes, execute_agy_launch, fetch_agy_models, AgyContextChip, AgyModalAction,
    AgyModalContext, AgyModalState, AgyModelEntry, LiveAgyPane,
};
use dash_ui::cross_dash::{
    build_target_args, classify_cross_dash_url, resolve_sibling_binary, spawn_in_kmux_tab,
};
use dash_ui::focus::{should_sync_on_focus_gain, FocusState};
use dash_ui::footer::{DynamicFooter, FooterModel, KeyHint, Toast};
use dash_ui::modals::{
    open_url, ExitAction, ExitModal, HelpEntry, HelpModal, HelpSection, LinkItem, LinkPickerAction,
    LinkPickerModal, OpenUrlStatus, EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, compute_image_cell_size,
    copy_to_clipboard, delete_kitty_images, emit_kitty_placements, emit_osc8_overlay_with_cursor,
    encode_kitty_transmit_png, enter_terminal, is_kitty, is_kmux_managed, query_terminal_cell_size,
    restore_terminal, run_external_editor, set_pin_icon, set_window_title, HyperlinkRegistry,
    KittyPlacement,
};
use dash_ui::theme::{self, ThemeMode, ThemeWatcher};
use image::ImageFormat;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::Terminal;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};

use crate::cache::DriveCache;
use crate::config::{AppPaths, Config};
use crate::drive_api::{guess_mime_from_path, DriveApi};
use crate::model::{
    format_size, parse_file_id_or_url, sort_items, CreateKind, DriveAbout, DriveItem,
    DrivePermission, DriveRoot, SortOrder, TaskEntry, TaskKind, TaskStatus, MIME_DOC, MIME_FOLDER,
    MIME_SHEET, ROOT_MY_DRIVE_ID, ROOT_TRASH_ID, SEARCH_RESULTS_ID,
};
use crate::state::{BreadcrumbSegment, RootTabSavedState, UiState};
use crate::ui::columns::{format_csv_preview, render_columns, ColumnsView, PreviewContent};
use crate::ui::login::{LoginModal, LoginModalAction};
use crate::ui::modals::{
    ConfirmAction, ConfirmModal, ExportPickerAction, ExportPickerModal, InspectorAction,
    InspectorModal, LocalPickerAction, LocalPickerModal, PromptAction, PromptKind, PromptModal,
    SharingAction, SharingModal, SortModal, SortModalAction, TasksAction, TasksModal, ViewerAction,
    ViewerModal,
};
use crate::ui::{render_header, ClipboardMode, HeaderState, LayoutMetrics};

/// Material Design `md-google_drive` Nerd Font glyph for pinned kitty-mux tabs.
pub const PIN_ICON_DRIVE: &str = "\u{f02b6}";

const PREVIEW_TEXT_CAP_BYTES: usize = 128 * 1024;
const PREVIEW_IMAGE_CAP_BYTES: usize = 6 * 1024 * 1024;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingChord {
    G,
    C,
}

#[derive(Debug, Clone)]
struct RootTabState {
    stack: Vec<BreadcrumbSegment>,
    cursor_by_folder: HashMap<String, String>,
    scroll: usize,
    local_filter: String,
    selected_ids: HashSet<String>,
    visual_anchor: Option<usize>,
}

impl RootTabState {
    fn new(root: DriveRoot) -> Self {
        Self {
            stack: vec![BreadcrumbSegment {
                id: root.virtual_id().to_string(),
                name: root.full_label().to_string(),
            }],
            cursor_by_folder: HashMap::new(),
            scroll: 0,
            local_filter: String::new(),
            selected_ids: HashSet::new(),
            visual_anchor: None,
        }
    }

    fn current_folder_id(&self) -> &str {
        self.stack
            .last()
            .map(|s| s.id.as_str())
            .unwrap_or(ROOT_MY_DRIVE_ID)
    }

    fn parent_folder_id(&self) -> Option<&str> {
        if self.stack.len() >= 2 {
            Some(self.stack[self.stack.len() - 2].id.as_str())
        } else {
            None
        }
    }

    fn breadcrumbs(&self) -> Vec<String> {
        self.stack.iter().map(|s| s.name.clone()).collect()
    }
}

#[derive(Debug, Clone)]
struct SearchState {
    query: String,
    items: Vec<DriveItem>,
    loading: bool,
    cursor: usize,
    scroll: usize,
    selected_ids: HashSet<String>,
    visual_anchor: Option<usize>,
}

#[derive(Debug, Clone)]
struct ClipboardState {
    mode: ClipboardMode,
    items: Vec<DriveItem>,
}

#[derive(Debug)]
enum AppEvent {
    FolderLoaded {
        folder_id: String,
        items: Vec<DriveItem>,
        next_page_token: Option<String>,
        append: bool,
    },
    FolderLoadFailed {
        folder_id: String,
        error: String,
    },
    AboutLoaded(DriveAbout),
    SearchLoaded {
        query: String,
        items: Vec<DriveItem>,
    },
    SearchFailed {
        query: String,
        error: String,
    },
    PreviewTextLoaded {
        file_id: String,
        lines: Vec<String>,
        truncated: bool,
        kind_hint: String,
    },
    PreviewImageLoaded {
        file_id: String,
        cache_key: String,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        caption: String,
    },
    PreviewFailed {
        file_id: String,
        error: String,
    },
    ViewerLoaded {
        lines: Vec<String>,
    },
    PermissionsLoaded {
        file_id: String,
        permissions: Vec<DrivePermission>,
    },
    PermissionsFailed {
        file_id: String,
        error: String,
    },
    MutationDone {
        toast: String,
        refresh_folders: Vec<String>,
        last_trashed: Option<Vec<(String, String)>>,
    },
    MutationFailed(String),
    TaskProgress {
        task_id: u64,
        pct: Option<u8>,
    },
    TaskFinished {
        task_id: u64,
        toast: String,
        refresh_folder: Option<String>,
    },
    TaskFailed {
        task_id: u64,
        error: String,
    },
    JumpToParentReady {
        parent_id: String,
        parent_name: String,
        target_file_id: String,
    },
    LoginSessionReady {
        auth_url: String,
        ssh_tunnel_cmd: String,
        port: u16,
    },
    LoginSucceeded,
    LoginFailed(String),
    AgyPanesLoaded(Vec<LiveAgyPane>),
    AgyModelsLoaded(Vec<AgyModelEntry>),
}

pub struct App {
    pub config: Config,
    pub config_path: PathBuf,
    pub paths: AppPaths,
    pub offline: bool,
    pub poll_interval_secs: u64,

    api: Option<DriveApi>,
    cache: DriveCache,
    tabs: [RootTabState; 6],
    active_root: DriveRoot,
    sort: SortOrder,
    search: Option<SearchState>,
    clipboard: Option<ClipboardState>,
    last_trashed: Vec<(String, String)>,

    // Loading & Preview state
    loading_folders: HashSet<String>,
    folder_errors: HashMap<String, String>,
    about_loading: bool,
    preview_target_id: Option<String>,
    preview_content: PreviewContent,
    preview_scroll: usize,
    kitty_supported: bool,
    next_kitty_id: u32,
    kitty_transmitted: HashMap<String, (u32, u32, u32)>, // cache_key -> (id, w, h)
    kitty_has_placement: bool,

    // Background tasks
    tasks: Vec<TaskEntry>,
    next_task_id: u64,

    // Modals & UI helpers
    pending_chord: Option<PendingChord>,
    prompt_modal: PromptModal,
    local_picker: LocalPickerModal,
    export_picker: ExportPickerModal,
    sort_modal: SortModal,
    inspector_modal: InspectorModal,
    sharing_modal: SharingModal,
    viewer_modal: ViewerModal,
    agy_modal: AgyModalState,
    link_picker: LinkPickerModal,
    tasks_modal: TasksModal,
    confirm_modal: ConfirmModal,
    login_modal: LoginModal,
    help_modal: HelpModal,
    exit_modal: ExitModal,

    // Async event bus & login cancellation
    tx: mpsc::UnboundedSender<AppEvent>,
    rx: mpsc::UnboundedReceiver<AppEvent>,
    login_task: Option<tokio::task::JoinHandle<()>>,
    login_manual_tx: Option<oneshot::Sender<String>>,

    // Theme, focus, footer, layout hitboxes
    theme_watcher: ThemeWatcher,
    focus: FocusState,
    footer: FooterModel,
    hyperlinks: HyperlinkRegistry,
    layout: LayoutMetrics,
    last_sync_at: Option<Instant>,
    open_target_on_start: Option<String>,
}

impl App {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        paths: AppPaths,
        open_target: Option<String>,
        offline: bool,
        poll_interval_secs: u64,
    ) -> Result<Self> {
        paths.ensure_dirs()?;
        let cache = DriveCache::load(
            paths.metadata_cache_file.clone(),
            paths.blob_cache_dir.clone(),
            config.cache_max_mb,
        );
        let saved = UiState::load(&paths.state_file);

        let mut tabs = [
            RootTabState::new(DriveRoot::MyDrive),
            RootTabState::new(DriveRoot::SharedWithMe),
            RootTabState::new(DriveRoot::SharedDrives),
            RootTabState::new(DriveRoot::Starred),
            RootTabState::new(DriveRoot::Recent),
            RootTabState::new(DriveRoot::Trash),
        ];

        for root in DriveRoot::ALL {
            let key = format!("{root:?}");
            if let Some(st) = saved.root_tabs.get(&key) {
                let tab = &mut tabs[root.index()];
                if !st.stack.is_empty() {
                    tab.stack = st.stack.clone();
                }
                tab.cursor_by_folder = st.cursor_by_folder.clone();
            }
        }

        let (tx, rx) = mpsc::unbounded_channel();

        let secret_path = config.resolved_client_secret_path(&paths);
        let api = if offline {
            None
        } else {
            TokenManager::load(&secret_path, &paths.token_file)
                .ok()
                .map(DriveApi::new)
        };

        let mut app = Self {
            config,
            config_path,
            paths,
            offline,
            poll_interval_secs,
            api,
            cache,
            tabs,
            active_root: saved.active_root,
            sort: saved.sort,
            search: None,
            clipboard: None,
            last_trashed: Vec::new(),
            loading_folders: HashSet::new(),
            folder_errors: HashMap::new(),
            about_loading: false,
            preview_target_id: None,
            preview_content: PreviewContent::None,
            preview_scroll: 0,
            kitty_supported: is_kitty(),
            next_kitty_id: 1,
            kitty_transmitted: HashMap::new(),
            kitty_has_placement: false,
            tasks: Vec::new(),
            next_task_id: 1,
            pending_chord: None,
            prompt_modal: PromptModal::default(),
            local_picker: LocalPickerModal::default(),
            export_picker: ExportPickerModal::default(),
            sort_modal: SortModal::default(),
            inspector_modal: InspectorModal::default(),
            sharing_modal: SharingModal::default(),
            viewer_modal: ViewerModal::default(),
            agy_modal: AgyModalState::default(),
            link_picker: LinkPickerModal::default(),
            tasks_modal: TasksModal::default(),
            confirm_modal: ConfirmModal::default(),
            login_modal: LoginModal::default(),
            help_modal: HelpModal::new(build_help_sections()),
            exit_modal: ExitModal::for_app("drive-dash"),
            tx,
            rx,
            login_task: None,
            login_manual_tx: None,
            theme_watcher: ThemeWatcher::new(),
            focus: FocusState::new(),
            footer: FooterModel::default(),
            hyperlinks: HyperlinkRegistry::new(),
            layout: LayoutMetrics::default(),
            last_sync_at: None,
            open_target_on_start: open_target.map(|s| parse_file_id_or_url(&s)),
        };

        // Ensure auth or open login wizard automatically on startup when online
        if !app.offline && app.api.is_none() {
            app.open_login_wizard();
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
            let _ = set_pin_icon(&mut stdout, PIN_ICON_DRIVE);
            let _ = set_window_title(&mut stdout, "drive-dash");
        }

        // Verify Drive scope on existing shared token; if missing, prompt incremental login
        if let Some(ref api) = self.api {
            if !api.has_drive_scope().await {
                self.footer.toast = Some(Toast::warning(
                    "Google token missing Drive scope — authorize to grant Drive access",
                ));
                self.open_login_wizard();
            } else {
                self.fetch_about();
                self.fetch_current_folder(false);
                if let Some(parent) = self
                    .active_tab()
                    .parent_folder_id()
                    .map(ToString::to_string)
                {
                    self.fetch_folder(parent, false);
                }
                if let Some(target_id) = self.open_target_on_start.take() {
                    self.jump_to_file_id(target_id);
                }
            }
        }

        let mut last_tick = Instant::now();
        let tick_rate = Duration::from_millis(40);

        loop {
            if should_restart.load(AtomicOrdering::Relaxed) {
                self.persist_state();
                return Ok(AppExit::Restart);
            }
            if should_exit.load(AtomicOrdering::Relaxed) {
                self.persist_state();
                return Ok(AppExit::Quit);
            }

            // Drain all pending async backend events before drawing
            while let Ok(ev) = self.rx.try_recv() {
                self.handle_app_event(ev);
            }

            if last_tick.elapsed() >= Duration::from_millis(80) {
                self.on_tick();
                last_tick = Instant::now();
            }

            // Sync preview whenever cursor target changed
            self.ensure_preview_current();

            // Render frame
            self.draw_frame(terminal)?;

            // Zero-latency input polling (returns immediately on keypress/mouse/resize)
            if event::poll(tick_rate)? {
                let term_ev = event::read()?;
                if let Some(exit) = self.handle_terminal_event(term_ev, terminal).await? {
                    self.persist_state();
                    return Ok(exit);
                }
            }
        }
    }

    fn on_tick(&mut self) {
        self.focus.tick();
        self.footer.tick_spinner();
        self.footer.prune_expired_toast();
        self.login_modal.tick();
        self.agy_modal.tick();
        let _ = self.theme_watcher.poll();

        // Focus-aware adaptive periodic background refresh of active folder
        if !self.offline && self.api.is_some() && self.poll_interval_secs > 0 {
            let focused_active = Duration::from_secs(self.poll_interval_secs);
            let unfocused_idle = Duration::from_secs(self.poll_interval_secs.saturating_mul(5));
            let interval = self.focus.sync_interval(focused_active, unfocused_idle);
            if self.last_sync_at.is_some_and(|t| t.elapsed() >= interval) && !self.any_modal_open()
            {
                self.fetch_current_folder(false);
            }
        }
    }

    fn persist_state(&self) {
        let mut root_tabs = HashMap::new();
        for root in DriveRoot::ALL {
            let tab = &self.tabs[root.index()];
            root_tabs.insert(
                format!("{root:?}"),
                RootTabSavedState {
                    stack: tab.stack.clone(),
                    cursor_by_folder: tab.cursor_by_folder.clone(),
                },
            );
        }
        let st = UiState {
            active_root: self.active_root,
            sort: self.sort,
            root_tabs,
        };
        let _ = st.save(&self.paths.state_file);
        let _ = self.cache.save_metadata();
    }

    fn active_tab(&self) -> &RootTabState {
        &self.tabs[self.active_root.index()]
    }

    fn active_tab_mut(&mut self) -> &mut RootTabState {
        &mut self.tabs[self.active_root.index()]
    }

    fn any_modal_open(&self) -> bool {
        self.prompt_modal.open
            || self.local_picker.open
            || self.export_picker.open
            || self.sort_modal.open
            || self.inspector_modal.open
            || self.sharing_modal.open
            || self.viewer_modal.open
            || self.agy_modal.open
            || self.link_picker.open
            || self.tasks_modal.open
            || self.confirm_modal.open
            || self.login_modal.open
            || self.help_modal.open
            || self.exit_modal.open
    }

    /// Return the currently visible, sorted, locally-filtered items in the center column.
    fn visible_current_items(&self) -> Vec<DriveItem> {
        if let Some(ref search) = self.search {
            let mut items = search.items.clone();
            sort_items(&mut items, self.sort);
            return items;
        }
        let tab = self.active_tab();
        let fid = tab.current_folder_id();
        let mut items = self
            .cache
            .get_folder(fid)
            .map(|c| c.items.clone())
            .unwrap_or_default();
        if !tab.local_filter.trim().is_empty() {
            let needle = tab.local_filter.to_lowercase();
            items.retain(|i| i.name.to_lowercase().contains(&needle));
        }
        sort_items(&mut items, self.sort);
        items
    }

    fn visible_parent_items(&self) -> Option<Vec<DriveItem>> {
        if self.search.is_some() {
            return None;
        }
        let parent_id = self.active_tab().parent_folder_id()?;
        let mut items = self
            .cache
            .get_folder(parent_id)
            .map(|c| c.items.clone())
            .unwrap_or_default();
        sort_items(&mut items, self.sort);
        Some(items)
    }

    fn current_cursor_index(&self, items: &[DriveItem]) -> usize {
        if items.is_empty() {
            return 0;
        }
        if let Some(ref search) = self.search {
            return search.cursor.min(items.len() - 1);
        }
        let tab = self.active_tab();
        let fid = tab.current_folder_id();
        if let Some(cid) = tab.cursor_by_folder.get(fid) {
            if let Some(idx) = items.iter().position(|i| i.id == *cid) {
                return idx;
            }
        }
        0
    }

    fn set_current_cursor(&mut self, items: &[DriveItem], new_idx: usize) {
        if items.is_empty() {
            return;
        }
        let clamped = new_idx.min(items.len() - 1);
        let id = items[clamped].id.clone();
        if let Some(ref mut search) = self.search {
            search.cursor = clamped;
        } else {
            let tab = self.active_tab_mut();
            let fid = tab.current_folder_id().to_string();
            tab.cursor_by_folder.insert(fid, id);
        }
        self.preview_scroll = 0;
    }

    fn current_item(&self) -> Option<DriveItem> {
        let items = self.visible_current_items();
        if items.is_empty() {
            return None;
        }
        let idx = self.current_cursor_index(&items);
        items.get(idx).cloned()
    }

    /// Return multi-selected items (or visual range), falling back to the single cursor item.
    fn target_items(&self) -> Vec<DriveItem> {
        let items = self.visible_current_items();
        if items.is_empty() {
            return Vec::new();
        }
        let cursor = self.current_cursor_index(&items);
        let (selected_ids, visual_anchor) = match &self.search {
            Some(s) => (&s.selected_ids, s.visual_anchor),
            None => {
                let tab = self.active_tab();
                (&tab.selected_ids, tab.visual_anchor)
            }
        };

        if let Some(anchor) = visual_anchor {
            let lo = anchor.min(cursor);
            let hi = anchor.max(cursor).min(items.len() - 1);
            return items[lo..=hi].to_vec();
        }
        if !selected_ids.is_empty() {
            let chosen: Vec<DriveItem> = items
                .iter()
                .filter(|i| selected_ids.contains(&i.id))
                .cloned()
                .collect();
            if !chosen.is_empty() {
                return chosen;
            }
        }
        items.get(cursor).cloned().into_iter().collect()
    }

    fn clear_selection(&mut self) {
        if let Some(ref mut s) = self.search {
            s.selected_ids.clear();
            s.visual_anchor = None;
        } else {
            let tab = self.active_tab_mut();
            tab.selected_ids.clear();
            tab.visual_anchor = None;
        }
    }

    fn active_tasks_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| matches!(t.status, TaskStatus::Running { .. }))
            .count()
    }

    fn push_task(&mut self, kind: TaskKind, label: String, detail: String) -> u64 {
        let id = self.next_task_id;
        self.next_task_id += 1;
        self.tasks.push(TaskEntry {
            id,
            kind,
            label,
            detail,
            status: TaskStatus::Running { progress_pct: None },
            started_at: Utc::now(),
        });
        id
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn draw_frame(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
        let items = self.visible_current_items();
        let cursor = self.current_cursor_index(&items);
        let parent_items = self.visible_parent_items();
        let parent_active_id = self.active_tab().stack.last().map(|s| s.id.clone());

        // Adjust scroll to keep cursor visible and clamp empty bottom space
        let list_rows = if self.layout.current_list_rows > 0 {
            self.layout.current_list_rows
        } else {
            terminal
                .size()
                .map(|s| usize::from(s.height.saturating_sub(5)).max(1))
                .unwrap_or(20)
        };
        let max_scroll = items.len().saturating_sub(list_rows);
        let scroll = if let Some(ref mut s) = self.search {
            if cursor < s.scroll {
                s.scroll = cursor;
            } else if cursor >= s.scroll + list_rows {
                s.scroll = cursor + 1 - list_rows;
            }
            s.scroll = s.scroll.min(max_scroll);
            s.scroll
        } else {
            let tab = self.active_tab_mut();
            if cursor < tab.scroll {
                tab.scroll = cursor;
            } else if cursor >= tab.scroll + list_rows {
                tab.scroll = cursor + 1 - list_rows;
            }
            tab.scroll = tab.scroll.min(max_scroll);
            tab.scroll
        };

        let (selected_ids, visual_range) = match &self.search {
            Some(s) => (
                s.selected_ids.clone(),
                s.visual_anchor.map(|a| (a.min(cursor), a.max(cursor))),
            ),
            None => {
                let tab = self.active_tab();
                (
                    tab.selected_ids.clone(),
                    tab.visual_anchor.map(|a| (a.min(cursor), a.max(cursor))),
                )
            }
        };

        let clipboard_ids: HashSet<String> = self
            .clipboard
            .as_ref()
            .map(|c| c.items.iter().map(|i| i.id.clone()).collect())
            .unwrap_or_default();
        let clipboard_mode = self.clipboard.as_ref().map(|c| c.mode);
        let preview_item = items.get(cursor).cloned();
        let current_folder_id = self.active_tab().current_folder_id().to_string();
        let current_loading = if let Some(ref s) = self.search {
            s.loading
        } else {
            self.loading_folders.contains(&current_folder_id)
        };
        let current_error = if self.search.is_some() {
            None
        } else {
            self.folder_errors.get(&current_folder_id).cloned()
        };

        // Update footer model
        let active_tasks = self.active_tasks_count();
        self.footer.syncing = current_loading || active_tasks > 0;
        self.footer.sync_label = if active_tasks > 0 {
            Some(format!(
                "{} task{} running",
                active_tasks,
                if active_tasks == 1 { "" } else { "s" }
            ))
        } else {
            Some("Loading".to_string())
        };
        let total = items.len();
        let pos = if total == 0 { 0 } else { cursor + 1 };
        let chord_note = match self.pending_chord {
            Some(PendingChord::G) => " · g- (m/s/d/*/r/t/g/f)",
            Some(PendingChord::C) => " · c- (c link / n name / i id)",
            None => "",
        };
        self.footer.summary = format!(
            "{} · {pos}/{total}{chord_note}",
            if self.search.is_some() {
                "Search"
            } else {
                self.active_root.full_label()
            }
        );
        self.footer.selected_count = selected_ids.len();
        self.footer.right_text = self.last_sync_at.map(|t| {
            let secs = t.elapsed().as_secs();
            if secs < 5 {
                "synced just now ".to_string()
            } else if secs < 60 {
                format!("synced {secs}s ago ")
            } else {
                format!("synced {}m ago ", secs / 60)
            }
        });
        self.footer.hints = self.build_footer_hints(preview_item.as_ref());

        let breadcrumbs = self.active_tab().breadcrumbs();
        let local_filter = self.active_tab().local_filter.clone();
        let search_query = self.search.as_ref().map(|s| s.query.clone());
        let about = self.cache.data.about.clone();
        let theme_mode = self.theme_watcher.mode();
        let any_modal = self.any_modal_open();

        self.hyperlinks.clear();
        let mut cursor_pos: Option<(u16, u16)> = None;
        let mut new_metrics = LayoutMetrics::default();

        let completed = terminal.draw(|frame| {
            let area = frame.area();
            let buf = frame.buffer_mut();

            let vchunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Min(4),
                    Constraint::Length(2),
                ])
                .split(area);

            let header_state = HeaderState {
                active_root: self.active_root,
                breadcrumbs: &breadcrumbs,
                search_query: search_query.as_deref(),
                local_filter: &local_filter,
                clipboard_count: clipboard_ids.len(),
                clipboard_mode,
                sort: self.sort,
                active_tasks,
                about: about.as_ref(),
                offline: self.offline,
            };
            new_metrics.root_tab_rects = render_header(vchunks[0], buf, &header_state);

            let col_view = ColumnsView {
                parent_items: parent_items.as_deref(),
                parent_active_id: parent_active_id.as_deref(),
                current_items: &items,
                current_loading,
                current_error: current_error.as_deref(),
                cursor,
                scroll,
                selected_ids: &selected_ids,
                visual_range,
                clipboard_ids: &clipboard_ids,
                clipboard_mode,
                preview_item: preview_item.as_ref(),
                preview_content: &self.preview_content,
                preview_scroll: self.preview_scroll,
                show_parent: self.config.show_parent,
                icon_style: self.config.icons,
                inline_images_enabled: self.config.inline_images && self.kitty_supported,
                spinner_tick: self.footer.spinner_tick,
            };
            render_columns(
                vchunks[1],
                buf,
                &col_view,
                &mut self.hyperlinks,
                &mut new_metrics,
            );

            // Render bottom dynamic footer
            ratatui::widgets::Widget::render(DynamicFooter::new(&self.footer), vchunks[2], buf);

            // Render active floating modal (topmost first)
            if self.viewer_modal.open {
                self.viewer_modal.render(area, buf);
            }
            if self.tasks_modal.open {
                self.tasks_modal.render(area, buf, &self.tasks);
            }
            if self.inspector_modal.open {
                self.inspector_modal.render(area, buf, &mut self.hyperlinks);
            }
            if self.sharing_modal.open {
                cursor_pos = self.sharing_modal.render(area, buf);
            }
            if self.local_picker.open {
                self.local_picker.render(area, buf);
            }
            if self.export_picker.open {
                self.export_picker.render(area, buf);
            }
            if self.sort_modal.open {
                self.sort_modal.render(area, buf);
            }
            if self.prompt_modal.open {
                cursor_pos = self.prompt_modal.render(area, buf);
            }
            if self.confirm_modal.open {
                self.confirm_modal.render(area, buf);
            }
            if self.login_modal.open {
                cursor_pos = self.login_modal.render(area, buf, &mut self.hyperlinks);
            }
            if self.link_picker.open {
                self.link_picker.render(area, buf);
            }
            if self.agy_modal.open {
                cursor_pos = self.agy_modal.render(area, buf);
            }
            if self.help_modal.open {
                self.help_modal.render(area, buf);
            }
            if self.exit_modal.open {
                self.exit_modal.render(area, buf);
            }

            if theme_mode == ThemeMode::Light {
                theme::remap_buffer_to_latte(buf);
            }

            if let Some((cx, cy)) = cursor_pos {
                frame.set_cursor_position((cx, cy));
            }
        })?;

        self.layout = new_metrics;

        // Post-draw overlays: OSC 8 hyperlinks (using the just-rendered `completed.buffer`,
        // not `current_buffer_mut()` which was already swapped/reset) + Kitty inline preview.
        {
            let mut stdout = io::stdout();
            let _ = emit_osc8_overlay_with_cursor(
                &mut stdout,
                completed.buffer,
                &self.hyperlinks,
                cursor_pos,
            );

            if self.kitty_supported && self.config.inline_images {
                if !any_modal {
                    if let (
                        Some(img_rect),
                        PreviewContent::Image {
                            image_id,
                            width,
                            height,
                            ..
                        },
                    ) = (self.layout.preview_image_rect, &self.preview_content)
                    {
                        let cell_px = query_terminal_cell_size();
                        let (cols, rows) = compute_image_cell_size(
                            *width,
                            *height,
                            img_rect.width,
                            img_rect.height,
                            cell_px,
                        );
                        let placement = KittyPlacement {
                            image_id: *image_id,
                            col: img_rect.x,
                            row: img_rect.y,
                            cols,
                            rows,
                            src_y: 0,
                            src_h: 0,
                        };
                        let _ = emit_kitty_placements(&mut stdout, &[placement], cursor_pos);
                        self.kitty_has_placement = true;
                    } else if self.kitty_has_placement {
                        let _ = emit_kitty_placements(&mut stdout, &[], cursor_pos);
                        self.kitty_has_placement = false;
                    }
                } else if self.kitty_has_placement {
                    let _ = emit_kitty_placements(&mut stdout, &[], cursor_pos);
                    self.kitty_has_placement = false;
                }
            }
        }

        Ok(())
    }

    fn build_footer_hints(&self, item: Option<&DriveItem>) -> Vec<KeyHint> {
        if self.api.is_none() && !self.offline {
            return vec![
                KeyHint::enabled("L", "Sign In"),
                KeyHint::enabled("Esc", "Exit"),
            ];
        }
        let has_item = item.is_some();
        let in_trash = self.active_root == DriveRoot::Trash && self.search.is_none();
        let is_gdocs_target = item.is_some_and(is_gdocs_supported_item);
        let can_edit = item.is_some_and(|i| !i.is_folder() && !i.is_google_workspace());
        let has_clip = self.clipboard.is_some();

        if in_trash {
            return vec![
                KeyHint::new("u", "Restore", has_item),
                KeyHint::new("D", "Delete Forever", has_item),
                KeyHint::enabled("Tab", "Switch Root"),
                KeyHint::enabled("R", "Refresh"),
            ];
        }

        vec![
            KeyHint::new("h/l", "Nav", true),
            KeyHint::new("o/O", "gdocs/Tab", is_gdocs_target),
            KeyHint::new("s", "Download", has_item),
            KeyHint::enabled("U", "Upload"),
            KeyHint::new("a", "Create", self.search.is_none()),
            KeyHint::new("y/x", "Copy/Cut", has_item),
            KeyHint::new("p", "Paste", has_clip && self.search.is_none()),
            KeyHint::new("e", "Edit", can_edit),
            KeyHint::new("P", "Share", has_item),
            KeyHint::new("B", "Browser", has_item),
            KeyHint::new("q/Q", "✦ AI", has_item),
            KeyHint::enabled("/", "Search"),
            KeyHint::enabled("w", "Tasks"),
        ]
    }

    // -----------------------------------------------------------------------
    // Input Handling
    // -----------------------------------------------------------------------

    async fn handle_terminal_event(
        &mut self,
        ev: Event,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<Option<AppExit>> {
        match ev {
            Event::FocusGained => {
                self.focus.on_focus_gained();
                if !self.offline
                    && self.api.is_some()
                    && should_sync_on_focus_gain(self.last_sync_at, Duration::from_secs(60))
                {
                    self.fetch_current_folder(false);
                }
                Ok(None)
            }
            Event::FocusLost => {
                self.focus.on_focus_lost();
                Ok(None)
            }
            Event::Paste(text) => {
                self.focus.on_key_interaction();
                self.handle_paste(&text);
                Ok(None)
            }
            Event::Mouse(mouse) => {
                self.focus.on_key_interaction();
                self.handle_mouse(mouse);
                Ok(None)
            }
            Event::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    return Ok(None);
                }
                let key = dash_ui::terminal::normalize_kitty_key_event(key);
                self.focus.on_key_interaction();
                self.handle_key(key, terminal).await
            }
            _ => Ok(None),
        }
    }

    fn handle_paste(&mut self, text: &str) {
        if self.agy_modal.open {
            self.agy_modal.handle_paste(text);
        } else if self.login_modal.open {
            let act = self.login_modal.handle_paste(text);
            self.handle_login_action(act);
        } else if self.prompt_modal.open {
            self.prompt_modal.input.insert_str(text);
        } else if self.sharing_modal.open && self.sharing_modal.adding {
            self.sharing_modal.add_email.insert_str(text);
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.any_modal_open() {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // Click on top root tab
                for (root, rect) in &self.layout.root_tab_rects {
                    if mouse.column >= rect.x
                        && mouse.column < rect.x + rect.width
                        && mouse.row >= rect.y
                        && mouse.row < rect.y + rect.height
                    {
                        self.switch_root(*root);
                        return;
                    }
                }
                // Click on current column item
                let col = self.layout.current_col;
                if mouse.column >= col.x
                    && mouse.column < col.x + col.width
                    && mouse.row >= col.y
                    && mouse.row < col.y + col.height
                {
                    let row_offset = usize::from(mouse.row - col.y);
                    let scroll = self
                        .search
                        .as_ref()
                        .map(|s| s.scroll)
                        .unwrap_or_else(|| self.active_tab().scroll);
                    let items = self.visible_current_items();
                    let target = scroll + row_offset;
                    if target < items.len() {
                        self.set_current_cursor(&items, target);
                    }
                }
            }
            MouseEventKind::ScrollDown => {
                let items = self.visible_current_items();
                let cur = self.current_cursor_index(&items);
                self.set_current_cursor(&items, cur.saturating_add(3));
            }
            MouseEventKind::ScrollUp => {
                let items = self.visible_current_items();
                let cur = self.current_cursor_index(&items);
                self.set_current_cursor(&items, cur.saturating_sub(3));
            }
            _ => {}
        }
    }

    async fn handle_key(
        &mut self,
        key: KeyEvent,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<Option<AppExit>> {
        // Route ExitModal first so a 2nd Ctrl-c confirms Quit via ExitModal::handle_key
        if self.exit_modal.open {
            return match self.exit_modal.handle_key(key) {
                ExitAction::Quit => Ok(Some(AppExit::Quit)),
                ExitAction::Restart => Ok(Some(AppExit::Restart)),
                _ => Ok(None),
            };
        }
        if self.help_modal.open {
            self.help_modal.handle_key(key);
            return Ok(None);
        }
        if self.agy_modal.open {
            match self.agy_modal.handle_key(key) {
                AgyModalAction::None | AgyModalAction::Close => {}
                AgyModalAction::EditPromptInExternalEditor => {
                    self.edit_agy_prompt_externally(terminal)?;
                }
                AgyModalAction::Launch(req) => {
                    let (ok, msg) = execute_agy_launch(&req);
                    self.footer.toast = Some(if ok {
                        Toast::success(msg)
                    } else {
                        Toast::error(msg)
                    });
                }
            }
            return Ok(None);
        }
        // Global 1st Ctrl-c -> ExitModal
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.exit_modal.open();
            return Ok(None);
        }
        if self.link_picker.open {
            match self.link_picker.handle_key(key) {
                LinkPickerAction::Open(url) => {
                    self.dispatch_cross_dash_url(&url, false, terminal)?;
                }
                LinkPickerAction::OpenNewTab(url) => {
                    self.dispatch_cross_dash_url(&url, true, terminal)?;
                }
                LinkPickerAction::OpenInBrowser(url) => {
                    self.open_url_in_browser(&url);
                }
                LinkPickerAction::Copy(_) => {
                    self.footer.toast = Some(Toast::success("Copied URL to clipboard"));
                }
                LinkPickerAction::Close | LinkPickerAction::None => {}
            }
            return Ok(None);
        }
        if self.login_modal.open {
            let act = self.login_modal.handle_key(key);
            self.handle_login_action(act);
            return Ok(None);
        }
        if self.confirm_modal.open {
            let act = self.confirm_modal.handle_key(key);
            self.handle_confirm_action(act);
            return Ok(None);
        }
        if self.prompt_modal.open {
            let act = self.prompt_modal.handle_key(key);
            self.handle_prompt_action(act);
            return Ok(None);
        }
        if self.sort_modal.open {
            if let SortModalAction::Apply(order) = self.sort_modal.handle_key(key) {
                self.sort = order;
                self.footer.toast = Some(Toast::info(format!(
                    "Sorted by {} {}",
                    order.key.label(),
                    if order.reverse { "↑" } else { "↓" }
                )));
            }
            return Ok(None);
        }
        if self.export_picker.open {
            if let ExportPickerAction::Selected {
                item_ids,
                ext,
                mime_type,
            } = self.export_picker.handle_key(key)
            {
                let default_dir = self.config.effective_download_dir();
                self.prompt_modal.open_prompt(
                    PromptKind::DownloadDir {
                        item_ids,
                        export_override: Some((ext.clone(), mime_type)),
                    },
                    format!("Download as .{ext}"),
                    "Destination directory (~ and Tab completion supported):",
                    &default_dir.to_string_lossy(),
                    "~/Downloads",
                );
            }
            return Ok(None);
        }
        if self.local_picker.open {
            if let LocalPickerAction::Upload(paths) = self.local_picker.handle_key(key) {
                self.enqueue_uploads(paths);
            }
            return Ok(None);
        }
        if self.sharing_modal.open {
            let act = self.sharing_modal.handle_key(key);
            self.handle_sharing_action(act);
            return Ok(None);
        }
        if self.inspector_modal.open {
            match self.inspector_modal.handle_key(key) {
                InspectorAction::OpenSharing => {
                    if let Some(item) = self.inspector_modal.item.clone() {
                        self.open_sharing_modal(&item);
                    }
                }
                InspectorAction::OpenBrowser => {
                    if let Some(item) = self.inspector_modal.item.clone() {
                        self.open_in_browser(&item);
                    }
                }
                InspectorAction::CopyLink => {
                    if let Some(item) = self.inspector_modal.item.clone() {
                        self.copy_text_toast(&item.browser_url(), "Copied Drive link");
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        if self.tasks_modal.open {
            if self.tasks_modal.handle_key(key) == TasksAction::ClearFinished {
                self.tasks
                    .retain(|t| matches!(t.status, TaskStatus::Running { .. }));
            }
            return Ok(None);
        }
        if self.viewer_modal.open {
            match self.viewer_modal.handle_key(key) {
                ViewerAction::EditExternal => {
                    if let Some(item) = self.current_item() {
                        self.edit_item_externally(&item, terminal).await?;
                    }
                }
                ViewerAction::Download => self.start_download_flow(),
                ViewerAction::OpenLinks => self.open_viewer_link_picker(),
                ViewerAction::OpenBrowser => {
                    if let Some(item) = self.current_item() {
                        self.open_in_browser(&item);
                    }
                }
                ViewerAction::OpenAiSplit => self.open_agy_modal(false),
                ViewerAction::OpenAiTab => self.open_agy_modal(true),
                _ => {}
            }
            return Ok(None);
        }

        // Handle pending 2-key chord (`g-` or `c-`)
        if let Some(chord) = self.pending_chord.take() {
            self.handle_chord_key(chord, key);
            return Ok(None);
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let items = self.visible_current_items();
        let cur = self.current_cursor_index(&items);

        match key.code {
            KeyCode::Char('?') => {
                self.help_modal.toggle();
            }
            KeyCode::Char('L') => {
                self.open_login_wizard();
            }
            KeyCode::Esc => {
                if self.search.is_some() {
                    self.search = None;
                    self.preview_target_id = None;
                } else if !self.active_tab().local_filter.is_empty() {
                    self.active_tab_mut().local_filter.clear();
                } else if !self.active_tab().selected_ids.is_empty()
                    || self.active_tab().visual_anchor.is_some()
                {
                    self.clear_selection();
                } else {
                    self.exit_modal.open();
                }
            }
            // Root tab switching
            KeyCode::Tab => self.switch_root(self.active_root.next()),
            KeyCode::BackTab => self.switch_root(self.active_root.prev()),
            KeyCode::Char(c @ '1'..='6') => {
                let idx = (c as usize) - ('1' as usize);
                self.switch_root(DriveRoot::from_index(idx));
            }
            // Vertical navigation
            KeyCode::Char('j') | KeyCode::Down => {
                self.set_current_cursor(&items, cur.saturating_add(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.set_current_cursor(&items, cur.saturating_sub(1));
            }
            KeyCode::Char('d') if ctrl => {
                self.set_current_cursor(&items, cur.saturating_add(14));
            }
            KeyCode::Char('u') if ctrl => {
                self.set_current_cursor(&items, cur.saturating_sub(14));
            }
            KeyCode::Char('G') => {
                if !items.is_empty() {
                    self.set_current_cursor(&items, items.len() - 1);
                }
            }
            // Preview pane scrolling
            KeyCode::Char('J') | KeyCode::PageDown => {
                self.preview_scroll = self.preview_scroll.saturating_add(6);
            }
            KeyCode::Char('K') | KeyCode::PageUp => {
                self.preview_scroll = self.preview_scroll.saturating_sub(6);
            }
            // Horizontal Miller navigation
            KeyCode::Char('h') | KeyCode::Left => {
                self.go_parent();
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => {
                if let Some(item) = items.get(cur).cloned() {
                    self.activate_item(item, terminal)?;
                }
            }
            // Selection & visual mode
            KeyCode::Char(' ') => {
                if let Some(item) = items.get(cur) {
                    let id = item.id.clone();
                    if let Some(ref mut s) = self.search {
                        if !s.selected_ids.remove(&id) {
                            s.selected_ids.insert(id);
                        }
                    } else {
                        let tab = self.active_tab_mut();
                        if !tab.selected_ids.remove(&id) {
                            tab.selected_ids.insert(id);
                        }
                    }
                    self.set_current_cursor(&items, cur.saturating_add(1));
                }
            }
            KeyCode::Char('v') => {
                if let Some(ref mut s) = self.search {
                    s.visual_anchor = if s.visual_anchor.is_some() {
                        None
                    } else {
                        Some(cur)
                    };
                } else {
                    let tab = self.active_tab_mut();
                    tab.visual_anchor = if tab.visual_anchor.is_some() {
                        None
                    } else {
                        Some(cur)
                    };
                }
            }
            KeyCode::Char('a') if ctrl => {
                let all_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
                if let Some(ref mut s) = self.search {
                    s.selected_ids = all_ids;
                } else {
                    self.active_tab_mut().selected_ids = all_ids;
                }
            }
            // Chords
            KeyCode::Char('g') => {
                self.pending_chord = Some(PendingChord::G);
            }
            KeyCode::Char('c') => {
                self.pending_chord = Some(PendingChord::C);
            }
            // Filter, Search, Sort, Refresh
            KeyCode::Char('f') => {
                let cur_filter = self.active_tab().local_filter.clone();
                self.prompt_modal.open_prompt(
                    PromptKind::LocalFilter,
                    "Filter Current Folder",
                    "Live name filter (empty clears):",
                    &cur_filter,
                    "filter text",
                );
            }
            KeyCode::Char('/') => {
                let init = self
                    .search
                    .as_ref()
                    .map(|s| s.query.clone())
                    .unwrap_or_default();
                self.prompt_modal.open_prompt(
                    PromptKind::GlobalSearch,
                    "Global Google Drive Search",
                    "Supports type:pdf, type:doc, type:sheet, type:folder, starred, owner:me",
                    &init,
                    "quarterly report type:pdf",
                );
            }
            KeyCode::Char('o') => {
                if let Some(item) = items.get(cur).cloned() {
                    if is_gdocs_supported_item(&item) {
                        self.open_in_gdocs_dash_inplace(&item, terminal)?;
                    } else {
                        self.activate_item(item, terminal)?;
                    }
                }
            }
            KeyCode::Char('S') | KeyCode::Char(',') => {
                self.sort_modal.open_with(self.sort);
            }
            KeyCode::Char('R') => {
                self.preview_target_id = None;
                self.about_loading = false;
                if self.cache.data.about.is_none() {
                    self.fetch_about();
                }
                self.fetch_current_folder(true);
                self.footer.toast = Some(Toast::info("Refreshing folder…"));
            }
            // Create & Mutate
            KeyCode::Char('a') => {
                if self.search.is_some() || !self.can_create_in_current_folder() {
                    self.footer.toast = Some(Toast::warning(
                        "Switch to My Drive or a folder to create items",
                    ));
                } else {
                    self.prompt_modal.open_prompt(
                        PromptKind::Create {
                            kind: CreateKind::Auto,
                        },
                        "Create New Item",
                        "Enter name (end with / for folder, or press Tab to choose Google Doc/Sheet/Slides):",
                        "",
                        "notes.md or projects/",
                    );
                }
            }
            KeyCode::Char('r') => {
                if let Some(item) = items.get(cur) {
                    self.prompt_modal.open_prompt(
                        PromptKind::Rename {
                            file_id: item.id.clone(),
                        },
                        "Rename",
                        format!("Rename \"{}\":", item.name),
                        &item.name,
                        "new name",
                    );
                }
            }
            KeyCode::Char('y') => {
                let targets = self.target_items();
                if !targets.is_empty() {
                    let count = targets.len();
                    self.clipboard = Some(ClipboardState {
                        mode: ClipboardMode::Yank,
                        items: targets,
                    });
                    self.clear_selection();
                    self.footer.toast = Some(Toast::info(format!(
                        "Yanked {count} item{} — navigate and press p to copy",
                        if count == 1 { "" } else { "s" }
                    )));
                }
            }
            KeyCode::Char('x') => {
                let targets = self.target_items();
                if !targets.is_empty() {
                    let count = targets.len();
                    self.clipboard = Some(ClipboardState {
                        mode: ClipboardMode::Cut,
                        items: targets,
                    });
                    self.clear_selection();
                    self.footer.toast = Some(Toast::info(format!(
                        "Cut {count} item{} — navigate and press p to move",
                        if count == 1 { "" } else { "s" }
                    )));
                }
            }
            KeyCode::Char('p') => {
                self.paste_clipboard();
            }
            KeyCode::Char('*') => {
                self.toggle_star_selected();
            }
            KeyCode::Char('d') => {
                self.trash_selected();
            }
            KeyCode::Char('u') => {
                self.undo_or_restore_trash();
            }
            KeyCode::Char('D') => {
                let targets = self.target_items();
                if !targets.is_empty() {
                    let pairs = targets.into_iter().map(|i| (i.id, i.name)).collect();
                    self.confirm_modal.open_permanent_delete(pairs);
                }
            }
            // Download / Upload / Edit
            KeyCode::Char('s') => {
                self.start_download_flow();
            }
            KeyCode::Char('U') => {
                if self.search.is_some() || !self.can_create_in_current_folder() {
                    self.footer.toast = Some(Toast::warning(
                        "Switch to My Drive or a folder to upload files",
                    ));
                } else {
                    self.prompt_modal.open_prompt(
                        PromptKind::UploadPath,
                        "Upload Local File or Folder",
                        "Enter local path (Tab completes, C-f opens visual browser):",
                        "~/",
                        "~/path/to/file.pdf",
                    );
                }
            }
            KeyCode::Char('e') => {
                if let Some(item) = items.get(cur).cloned() {
                    self.edit_item_externally(&item, terminal).await?;
                }
            }
            // Inspect / Share / Open / Tasks
            KeyCode::Char('i') => {
                if let Some(item) = items.get(cur).cloned() {
                    self.inspector_modal.open_for(item);
                }
            }
            KeyCode::Char('P') => {
                if let Some(item) = items.get(cur).cloned() {
                    self.open_sharing_modal(&item);
                }
            }
            KeyCode::Char('O') => {
                if let Some(item) = items.get(cur).cloned() {
                    if is_gdocs_supported_item(&item) {
                        self.open_in_gdocs_dash_new_tab(&item, terminal)?;
                    } else {
                        self.open_in_browser(&item);
                    }
                }
            }
            KeyCode::Char('B') => {
                if let Some(item) = items.get(cur).cloned() {
                    self.open_in_browser(&item);
                }
            }
            KeyCode::Char('w') => {
                self.tasks_modal.toggle();
            }
            KeyCode::Char('q') => {
                self.open_agy_modal(false);
            }
            KeyCode::Char('Q') => {
                self.open_agy_modal(true);
            }
            KeyCode::Char('z') => {
                self.config.show_parent = !self.config.show_parent;
                let msg = if self.config.show_parent {
                    "3-column layout (Parent | Current | Preview)"
                } else {
                    "2-column layout (Current | Preview)"
                };
                self.footer.toast = Some(Toast::info(msg));
            }
            _ => {}
        }
        Ok(None)
    }

    fn handle_chord_key(&mut self, chord: PendingChord, key: KeyEvent) {
        let KeyCode::Char(ch) = key.code else {
            return;
        };
        match chord {
            PendingChord::G => {
                if ch == 'g' {
                    let items = self.visible_current_items();
                    self.set_current_cursor(&items, 0);
                } else if ch == 'f' {
                    // Jump to highlighted item's parent folder (especially handy from Search/Recent/Starred)
                    if let Some(item) = self.current_item() {
                        self.jump_to_parent_of(&item);
                    }
                } else if let Some(root) = DriveRoot::from_g_chord(ch) {
                    self.switch_root(root);
                }
            }
            PendingChord::C => {
                if let Some(item) = self.current_item() {
                    match ch {
                        'c' | 'l' => self.copy_text_toast(&item.browser_url(), "Copied Drive link"),
                        'n' => self.copy_text_toast(&item.name, "Copied filename"),
                        'i' => self.copy_text_toast(&item.id, "Copied file ID"),
                        _ => {}
                    }
                }
            }
        }
    }

    fn switch_root(&mut self, root: DriveRoot) {
        self.search = None;
        self.active_root = root;
        self.preview_target_id = None;
        self.preview_scroll = 0;
        self.fetch_current_folder(false);
    }

    fn go_parent(&mut self) {
        if self.search.is_some() {
            self.search = None;
            self.preview_target_id = None;
            return;
        }
        let tab = self.active_tab_mut();
        if tab.stack.len() > 1 {
            let popped = tab.stack.pop();
            if let Some(seg) = popped {
                let cur_fid = tab.current_folder_id().to_string();
                tab.cursor_by_folder.insert(cur_fid, seg.id);
            }
            tab.local_filter.clear();
            tab.selected_ids.clear();
            tab.visual_anchor = None;
            self.preview_target_id = None;
            self.preview_scroll = 0;
            self.fetch_current_folder(false);
        }
    }

    fn activate_item(
        &mut self,
        item: DriveItem,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<()> {
        if item.is_folder() {
            let target_id = item.effective_id().to_string();
            let target_name = item.name.clone();
            if self.search.is_some() {
                self.search = None;
                self.active_root = DriveRoot::MyDrive;
                let tab = self.active_tab_mut();
                tab.stack = vec![
                    BreadcrumbSegment {
                        id: DriveRoot::MyDrive.virtual_id().to_string(),
                        name: DriveRoot::MyDrive.full_label().to_string(),
                    },
                    BreadcrumbSegment {
                        id: target_id,
                        name: target_name,
                    },
                ];
            } else {
                let tab = self.active_tab_mut();
                tab.stack.push(BreadcrumbSegment {
                    id: target_id,
                    name: target_name,
                });
                tab.local_filter.clear();
                tab.selected_ids.clear();
                tab.visual_anchor = None;
            }
            self.preview_target_id = None;
            self.preview_scroll = 0;
            self.fetch_current_folder(false);
            return Ok(());
        }

        if is_gdocs_supported_item(&item) {
            self.open_in_gdocs_dash_inplace(&item, terminal)?;
            return Ok(());
        }

        if item.is_google_workspace() {
            self.open_in_browser(&item);
            return Ok(());
        }

        // Non-Workspace file: open full-screen viewer modal
        self.open_viewer_for(&item);
        Ok(())
    }

    fn open_in_gdocs_dash_inplace(
        &mut self,
        item: &DriveItem,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<()> {
        let Some(args) =
            gdocs_dash_args_for_item(item, self.paths.account.as_deref(), self.offline)
        else {
            self.open_in_browser(item);
            return Ok(());
        };
        let bin = resolve_gdocs_dash_binary();

        // Suspend drive-dash TUI cleanly before handing terminal over to gdocs-dash
        {
            let mut stdout = io::stdout();
            let _ = delete_kitty_images(&mut stdout);
            let _ = execute!(stdout, DisableMouseCapture);
            let _ = restore_terminal();
            self.kitty_transmitted.clear();
            self.kitty_has_placement = false;
        }

        let status_res = std::process::Command::new(&bin).args(&args).status();

        // Restore drive-dash TUI cleanly after gdocs-dash exits
        enter_terminal()?;
        {
            let mut stdout = io::stdout();
            let _ = execute!(stdout, EnableMouseCapture);
            let _ = set_window_title(&mut stdout, "drive-dash");
            let _ = set_pin_icon(&mut stdout, PIN_ICON_DRIVE);
        }
        terminal.clear()?;

        match status_res {
            Ok(status) if status.success() => {
                self.preview_target_id = None;
                self.fetch_current_folder(true);
                self.footer.toast = Some(Toast::info(format!(
                    "Returned from gdocs-dash ({})",
                    item.name
                )));
            }
            Ok(status) => {
                self.footer.toast = Some(Toast::warning(format!(
                    "gdocs-dash exited with status {}",
                    status
                )));
            }
            Err(err) => {
                self.footer.toast = Some(Toast::error(format!(
                    "Failed to launch {} ({err}) — opening in browser",
                    bin.display()
                )));
                self.open_in_browser(item);
            }
        }
        Ok(())
    }

    fn open_in_gdocs_dash_new_tab(
        &mut self,
        item: &DriveItem,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<()> {
        let Some(args) =
            gdocs_dash_args_for_item(item, self.paths.account.as_deref(), self.offline)
        else {
            self.open_in_browser(item);
            return Ok(());
        };

        if !is_kmux_managed() {
            return self.open_in_gdocs_dash_inplace(item, terminal);
        }

        let gdocs_bin = resolve_gdocs_dash_binary();
        let kmux_bin = resolve_kmux_binary();
        let tab_title: String = item.name.chars().take(28).collect();
        let mut cmd = std::process::Command::new(&kmux_bin);
        cmd.args([
            "new-tab",
            "--location",
            "after",
            "--title",
            &tab_title,
            "--",
        ])
        .arg(&gdocs_bin)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

        match cmd.status() {
            Ok(st) if st.success() => {
                self.footer.toast = Some(Toast::success(format!(
                    "Opened \"{}\" in new kmux tab (gdocs-dash)",
                    item.name
                )));
                Ok(())
            }
            _ => {
                // Graceful fallback to in-place handoff if kmux bridge is unreachable
                self.open_in_gdocs_dash_inplace(item, terminal)
            }
        }
    }

    fn can_create_in_current_folder(&self) -> bool {
        let fid = self.active_tab().current_folder_id();
        fid == ROOT_MY_DRIVE_ID || !fid.starts_with("__")
    }

    fn open_viewer_link_picker(&mut self) {
        let mut osc8_links: Vec<LinkItem> = Vec::new();
        if let Some(item) = self.current_item() {
            osc8_links.push(LinkItem::new(item.name.clone(), item.browser_url()));
        }
        let body = self.viewer_modal.lines.join("\n");
        let links = LinkPickerModal::extract_links(&body, &osc8_links);
        if links.is_empty() {
            self.footer.toast = Some(Toast::info("No links found in viewer"));
        } else {
            self.link_picker.open_with_links(links);
        }
    }

    fn open_url_in_browser(&mut self, url: &str) {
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

    fn dispatch_cross_dash_url(
        &mut self,
        url: &str,
        new_tab: bool,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<()> {
        let target = classify_cross_dash_url(url);
        let Some((bin_name, tab_title, args)) =
            build_target_args(&target, self.paths.account.as_deref())
        else {
            self.open_url_in_browser(url);
            return Ok(());
        };
        let Some(bin) = resolve_sibling_binary(bin_name) else {
            self.open_url_in_browser(url);
            return Ok(());
        };

        if new_tab && spawn_in_kmux_tab(tab_title, &bin, &args) {
            self.footer.toast = Some(Toast::success(format!(
                "Opened in new kmux tab ({bin_name})"
            )));
            return Ok(());
        }

        // Suspend drive-dash TUI cleanly before handing terminal over to sibling dash
        {
            let mut stdout = io::stdout();
            let _ = delete_kitty_images(&mut stdout);
            let _ = execute!(stdout, DisableMouseCapture);
            let _ = restore_terminal();
            self.kitty_transmitted.clear();
            self.kitty_has_placement = false;
        }

        let status_res = std::process::Command::new(&bin).args(&args).status();

        // Restore drive-dash TUI cleanly after sibling dash exits
        enter_terminal()?;
        {
            let mut stdout = io::stdout();
            let _ = execute!(stdout, EnableMouseCapture);
            let _ = set_window_title(&mut stdout, "drive-dash");
            let _ = set_pin_icon(&mut stdout, PIN_ICON_DRIVE);
        }
        terminal.clear()?;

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
                self.open_url_in_browser(url);
            }
        }
        Ok(())
    }

    fn open_in_browser(&mut self, item: &DriveItem) {
        let url = item.browser_url();
        match open_url(&url, self.config.open_command.as_deref()) {
            OpenUrlStatus::Opened { .. } => {
                self.footer.toast =
                    Some(Toast::info(format!("Opened \"{}\" in browser", item.name)));
            }
            OpenUrlStatus::Fallback { .. } => {
                let _ = copy_to_clipboard(&url);
                self.footer.toast = Some(Toast::info(
                    "No local browser — copied Drive URL to clipboard",
                ));
            }
        }
    }

    fn copy_text_toast(&mut self, text: &str, msg: &str) {
        let _ = copy_to_clipboard(text);
        self.footer.toast = Some(Toast::success(msg));
    }

    fn open_agy_modal(&mut self, default_new_tab: bool) {
        let targets = if self.viewer_modal.open {
            self.current_item().into_iter().collect()
        } else {
            self.target_items()
        };
        if targets.is_empty() {
            self.footer.toast = Some(Toast::warning("No Drive item selected"));
            return;
        }
        let ctx = self.build_drive_agy_context(&targets);
        self.agy_modal
            .open_with_context(ctx, default_new_tab, Vec::new());

        let tx_panes = self.tx.clone();
        tokio::spawn(async move {
            let panes = discover_live_agy_panes().await;
            let _ = tx_panes.send(AppEvent::AgyPanesLoaded(panes));
        });
        let tx_models = self.tx.clone();
        tokio::spawn(async move {
            let models = fetch_agy_models("agy").await;
            let _ = tx_models.send(AppEvent::AgyModelsLoaded(models));
        });
    }

    fn build_drive_agy_context(&self, items: &[DriveItem]) -> AgyModalContext {
        let single = items.len() == 1;
        let preview_snippet: Option<String> = if single {
            let item = &items[0];
            let raw_lines: Option<&[String]> =
                if self.viewer_modal.open && !self.viewer_modal.loading {
                    Some(&self.viewer_modal.lines)
                } else if self.preview_target_id.as_deref() == Some(item.id.as_str()) {
                    match &self.preview_content {
                        PreviewContent::Text { lines, .. } => Some(lines.as_slice()),
                        _ => None,
                    }
                } else {
                    None
                };
            raw_lines.and_then(|lines| {
                let joined: String = lines.join("\n").chars().take(400).collect();
                let trimmed = joined.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            })
        } else {
            None
        };

        let mut chips = Vec::new();
        let (tab_title, preview_sender, preview_text) = if single {
            let item = &items[0];
            chips.push(AgyContextChip {
                label: if item.is_folder() { "Folder" } else { "File" }.to_string(),
                value: item.name.clone(),
                color: theme::MOCHA_BLUE,
            });
            chips.push(AgyContextChip {
                label: "Kind".to_string(),
                value: item.kind_label().to_string(),
                color: theme::MOCHA_MAUVE,
            });
            let owner = item.owner_display();
            if owner != "—" {
                chips.push(AgyContextChip {
                    label: "Owner".to_string(),
                    value: owner,
                    color: theme::MOCHA_TEAL,
                });
            }
            let title: String = format!("agy: {}", item.name).chars().take(28).collect();
            let snippet = preview_snippet
                .clone()
                .unwrap_or_else(|| format!("{} ({})", item.kind_label(), item.browser_url()));
            (title, Some(item.name.clone()), snippet)
        } else {
            chips.push(AgyContextChip {
                label: "Selected".to_string(),
                value: format!("{} items", items.len()),
                color: theme::MOCHA_BLUE,
            });
            chips.push(AgyContextChip {
                label: "Root".to_string(),
                value: self.active_root.full_label().to_string(),
                color: theme::MOCHA_MAUVE,
            });
            let names: Vec<&str> = items.iter().take(5).map(|i| i.name.as_str()).collect();
            let mut summary = names.join(", ");
            if items.len() > 5 {
                summary.push_str(&format!(" (+{} more)", items.len() - 5));
            }
            (
                format!("agy: {} Drive items", items.len()),
                Some(format!("{} selected items", items.len())),
                summary,
            )
        };

        let mut base_prompt = String::from("<DRIVE_CONTEXT>\n");
        base_prompt.push_str(&format!("Root: {}\n", self.active_root.full_label()));
        base_prompt.push_str(&format!("Selected items: {}\n", items.len()));
        for (idx, item) in items.iter().take(10).enumerate() {
            base_prompt.push_str(&format!(
                "\n{}. {}\n   Kind: {}\n   MIME: {}\n   ID: {}\n   URL: {}\n   Owner: {}\n",
                idx + 1,
                item.name,
                item.kind_label(),
                item.effective_mime(),
                item.effective_id(),
                item.browser_url(),
                item.owner_display(),
            ));
        }
        if items.len() > 10 {
            base_prompt.push_str(&format!("\n... (+{} more items)\n", items.len() - 10));
        }
        if let Some(snippet) = preview_snippet {
            base_prompt.push_str("\nPreview excerpt:\n");
            base_prompt.push_str(&snippet);
            base_prompt.push('\n');
        }
        base_prompt.push_str("</DRIVE_CONTEXT>\n");

        AgyModalContext {
            chips,
            preview_sender,
            preview_text,
            base_prompt,
            tab_title,
            cwd: std::env::current_dir().ok(),
        }
    }

    fn edit_agy_prompt_externally(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<()> {
        let tmp_path = std::env::temp_dir().join(format!(
            "drive-dash-agy-{}-{}.md",
            std::process::id(),
            Utc::now().timestamp_millis()
        ));
        let _ = fs::write(&tmp_path, self.agy_modal.prompt_input.text());

        {
            let mut stdout = io::stdout();
            let _ = delete_kitty_images(&mut stdout);
            let _ = execute!(stdout, DisableMouseCapture);
            let _ = restore_terminal();
            self.kitty_transmitted.clear();
            self.kitty_has_placement = false;
        }

        let status_res = run_external_editor(&tmp_path, self.config.editor.as_deref());

        enter_terminal()?;
        {
            let mut stdout = io::stdout();
            let _ = execute!(stdout, EnableMouseCapture);
            let _ = set_window_title(&mut stdout, "drive-dash");
            let _ = set_pin_icon(&mut stdout, PIN_ICON_DRIVE);
        }
        terminal.clear()?;

        if status_res.is_ok() {
            if let Ok(updated) = fs::read_to_string(&tmp_path) {
                self.agy_modal.prompt_input.set_text(updated.trim_end());
            }
        }
        let _ = fs::remove_file(&tmp_path);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Backend Fetches & Preview Pipeline
    // -----------------------------------------------------------------------

    fn fetch_about(&mut self) {
        if self.about_loading || self.offline {
            return;
        }
        let Some(api) = self.api.clone() else {
            return;
        };
        self.about_loading = true;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Ok(about) = api.get_about().await {
                let _ = tx.send(AppEvent::AboutLoaded(about));
            }
        });
    }

    fn fetch_current_folder(&mut self, force: bool) {
        let fid = self.active_tab().current_folder_id().to_string();
        self.fetch_folder(fid, force);
    }

    fn fetch_folder(&mut self, folder_id: String, force: bool) {
        if self.offline || folder_id == SEARCH_RESULTS_ID {
            return;
        }
        let Some(api) = self.api.clone() else {
            return;
        };
        if !force && self.loading_folders.contains(&folder_id) {
            return;
        }
        self.loading_folders.insert(folder_id.clone());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match api.list_folder(&folder_id, None).await {
                Ok(page) => {
                    let _ = tx.send(AppEvent::FolderLoaded {
                        folder_id,
                        items: page.items,
                        next_page_token: page.next_page_token,
                        append: false,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::FolderLoadFailed {
                        folder_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn ensure_preview_current(&mut self) {
        let item = self.current_item();
        let target_id = item.as_ref().map(|i| i.id.clone());
        if target_id == self.preview_target_id {
            return;
        }
        self.preview_target_id = target_id;
        self.preview_scroll = 0;

        let Some(item) = item else {
            self.preview_content = PreviewContent::None;
            return;
        };

        // 1. Folder preview: show cached listing immediately & refresh in background
        if item.is_folder() {
            let eff_id = item.effective_id().to_string();
            let cached = self.cache.get_folder(&eff_id).map(|f| {
                let mut v = f.items.clone();
                sort_items(&mut v, self.sort);
                v
            });
            let is_cached = cached.is_some();
            self.preview_content = PreviewContent::Folder {
                items: cached.unwrap_or_default(),
                loading: !is_cached && !self.offline && self.api.is_some(),
            };
            if !is_cached {
                self.fetch_folder(eff_id, false);
            }
            return;
        }

        let eff_id = item.effective_id().to_string();
        let ver_tag = item
            .modified_time
            .map(|t| t.timestamp().to_string())
            .unwrap_or_else(|| "0".to_string());

        // 2. Check cached Kitty image if applicable
        let wants_kitty_img = self.kitty_supported
            && self.config.inline_images
            && (item.is_image()
                || (item.is_pdf() && item.thumbnail_link.is_some())
                || (item.is_google_slide() && item.thumbnail_link.is_some()));

        if wants_kitty_img {
            let cache_key = format!("{eff_id}:{ver_tag}:img");
            if let Some(&(image_id, width, height)) = self.kitty_transmitted.get(&cache_key) {
                self.preview_content = PreviewContent::Image {
                    image_id,
                    width,
                    height,
                    caption: item.kind_label().to_string(),
                };
                return;
            }
            if let Some(png_bytes) = self.cache.read_blob(&eff_id, &ver_tag, "png") {
                if let Ok(img) = image::load_from_memory(&png_bytes) {
                    let (w, h) = (img.width(), img.height());
                    let id = self.transmit_kitty_png(&cache_key, &png_bytes, w, h);
                    self.preview_content = PreviewContent::Image {
                        image_id: id,
                        width: w,
                        height: h,
                        caption: item.kind_label().to_string(),
                    };
                    return;
                }
            }
        }

        // 3. Check cached text preview
        if item.is_text_like()
            || item.is_google_doc()
            || item.is_google_sheet()
            || item.is_google_slide()
        {
            if let Some(bytes) = self.cache.read_blob(&eff_id, &ver_tag, "text") {
                let text = String::from_utf8_lossy(&bytes).to_string();
                let (lines, kind_hint) = format_preview_text(&item, &text);
                self.preview_content = PreviewContent::Text {
                    lines,
                    truncated: bytes.len() >= PREVIEW_TEXT_CAP_BYTES,
                    kind_hint,
                };
                return;
            }
        }

        if self.offline || self.api.is_none() {
            self.preview_content = PreviewContent::Info(format!(
                "{}\nSize: {}\n(Offline mode — preview not cached)",
                item.kind_label(),
                item.size.map(format_size).unwrap_or_else(|| "Cloud".into())
            ));
            return;
        }

        let Some(api) = self.api.clone() else {
            return;
        };

        // Spawn async preview fetch
        self.preview_content = PreviewContent::Loading;
        let tx = self.tx.clone();
        let cache = self.cache.clone();
        let file_id = item.id.clone();

        tokio::spawn(async move {
            if wants_kitty_img {
                // Prefer Drive's pre-generated =s800 thumbnail for instant previews (avoids
                // downloading & PNG-encoding multi-megapixel camera JPEGs), falling back to raw bytes.
                let raw_res = if let Some(ref thumb) = item.thumbnail_link {
                    match api.fetch_thumbnail(thumb).await {
                        Ok(bytes) => Ok(bytes),
                        Err(_)
                            if item.is_image()
                                && item.size.unwrap_or(0) <= PREVIEW_IMAGE_CAP_BYTES as u64 =>
                        {
                            api.download_bytes(&eff_id, None).await
                        }
                        Err(err) => Err(err),
                    }
                } else if item.is_image()
                    && item.size.unwrap_or(0) <= PREVIEW_IMAGE_CAP_BYTES as u64
                {
                    api.download_bytes(&eff_id, None).await
                } else {
                    Err(anyhow::anyhow!("no thumbnail available"))
                };

                match raw_res {
                    Ok(raw) => {
                        let decode =
                            tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, u32, u32)> {
                                let img = image::load_from_memory(&raw)?;
                                let (orig_w, orig_h) = (img.width(), img.height());
                                let scaled = if orig_w > 1024 || orig_h > 1024 {
                                    img.thumbnail(1024, 1024)
                                } else {
                                    img
                                };
                                let (w, h) = (scaled.width(), scaled.height());
                                let mut png_out = Vec::new();
                                scaled.write_to(
                                    &mut std::io::Cursor::new(&mut png_out),
                                    ImageFormat::Png,
                                )?;
                                Ok((png_out, w, h))
                            })
                            .await;
                        if let Ok(Ok((png_bytes, width, height))) = decode {
                            let _ = cache.write_blob(&eff_id, &ver_tag, "png", &png_bytes);
                            let cache_key = format!("{eff_id}:{ver_tag}:img");
                            let _ = tx.send(AppEvent::PreviewImageLoaded {
                                file_id,
                                cache_key,
                                png_bytes,
                                width,
                                height,
                                caption: item.kind_label().to_string(),
                            });
                            return;
                        }
                    }
                    Err(err) if !item.is_google_slide() => {
                        let _ = tx.send(AppEvent::PreviewFailed {
                            file_id,
                            error: format!("Image preview unavailable: {err}"),
                        });
                        return;
                    }
                    _ => {}
                }
            }

            // Text / Workspace export preview
            let bytes_res = if item.is_google_doc() {
                match api.export_bytes(&eff_id, "text/markdown").await {
                    Ok(b) => Ok(b),
                    Err(_) => api.export_bytes(&eff_id, "text/plain").await,
                }
            } else if item.is_google_sheet() {
                api.export_bytes(&eff_id, "text/csv").await
            } else if item.is_google_slide() {
                api.export_bytes(&eff_id, "text/plain").await
            } else if item.is_text_like() {
                api.download_bytes(&eff_id, Some(PREVIEW_TEXT_CAP_BYTES))
                    .await
            } else {
                let summary = format!(
                    "Binary {} ({})\n\nPress s to download, O to open in Google Drive, or i for full metadata.",
                    item.kind_label(),
                    item.size.map(format_size).unwrap_or_else(|| "unknown size".into())
                );
                let _ = tx.send(AppEvent::PreviewTextLoaded {
                    file_id,
                    lines: summary.lines().map(ToString::to_string).collect(),
                    truncated: false,
                    kind_hint: item.kind_label().to_string(),
                });
                return;
            };

            match bytes_res {
                Ok(bytes) => {
                    let _ = cache.write_blob(&eff_id, &ver_tag, "text", &bytes);
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    let (lines, kind_hint) = format_preview_text(&item, &text);
                    let _ = tx.send(AppEvent::PreviewTextLoaded {
                        file_id,
                        lines,
                        truncated: bytes.len() >= PREVIEW_TEXT_CAP_BYTES,
                        kind_hint,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::PreviewFailed {
                        file_id,
                        error: format!("Preview error: {err}"),
                    });
                }
            }
        });
    }

    fn transmit_kitty_png(&mut self, cache_key: &str, png_bytes: &[u8], w: u32, h: u32) -> u32 {
        if let Some(&(id, _, _)) = self.kitty_transmitted.get(cache_key) {
            return id;
        }
        let id = self.next_kitty_id;
        self.next_kitty_id = self.next_kitty_id.wrapping_add(1).max(1);
        let seq = encode_kitty_transmit_png(id, png_bytes);
        let mut stdout = io::stdout();
        let _ = stdout.write_all(seq.as_bytes());
        let _ = stdout.flush();
        self.kitty_transmitted
            .insert(cache_key.to_string(), (id, w, h));
        id
    }

    fn open_viewer_for(&mut self, item: &DriveItem) {
        self.viewer_modal.open_loading(item.name.clone());
        let Some(api) = self.api.clone() else {
            self.viewer_modal
                .set_content(vec!["Offline mode — file content unavailable.".into()]);
            return;
        };
        let eff_id = item.effective_id().to_string();
        let item_clone = item.clone();
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let res = if item_clone.is_text_like() {
                api.download_bytes(&eff_id, Some(512 * 1024)).await
            } else {
                Ok(format!(
                    "File: {}\nType: {} ({})\nSize: {}\n\nBinary files cannot be displayed as text.\nPress s to download, O to open in Google Drive, or e to edit locally.",
                    item_clone.name,
                    item_clone.kind_label(),
                    item_clone.mime_type,
                    item_clone.size.map(format_size).unwrap_or_else(|| "—".into())
                )
                .into_bytes())
            };
            let lines = match res {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    format_preview_text(&item_clone, &text).0
                }
                Err(err) => vec![format!("Failed to load file: {err}")],
            };
            let _ = tx.send(AppEvent::ViewerLoaded { lines });
        });
    }

    // -----------------------------------------------------------------------
    // File Operations (Create, Rename, Paste, Star, Trash, Delete, Download, Upload, Edit)
    // -----------------------------------------------------------------------

    fn handle_prompt_action(&mut self, action: PromptAction) {
        match action {
            PromptAction::None | PromptAction::Cancel => {}
            PromptAction::OpenLocalPicker => {
                let start = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
                self.local_picker.open_at(start);
            }
            PromptAction::Submit { kind, value } => match kind {
                PromptKind::LocalFilter => {
                    self.active_tab_mut().local_filter = value;
                    self.preview_target_id = None;
                }
                PromptKind::GlobalSearch => {
                    self.run_global_search(value);
                }
                PromptKind::Rename { file_id } => {
                    self.rename_item(file_id, value);
                }
                PromptKind::Create { kind: create_kind } => {
                    if let Some((name, mime)) = create_kind.resolve(&value) {
                        self.create_item(name, mime);
                    }
                }
                PromptKind::DownloadDir {
                    item_ids,
                    export_override,
                } => {
                    let dest_dir = expand_tilde(Path::new(&value));
                    self.enqueue_downloads(item_ids, dest_dir, export_override);
                }
                PromptKind::UploadPath => {
                    let path = expand_tilde(Path::new(&value));
                    if !path.exists() {
                        self.footer.toast = Some(Toast::error(format!(
                            "Local path not found: {}",
                            path.display()
                        )));
                    } else {
                        self.enqueue_uploads(vec![path]);
                    }
                }
            },
        }
    }

    fn run_global_search(&mut self, query: String) {
        let Some(api) = self.api.clone() else {
            self.footer.toast = Some(Toast::warning("Global search requires online connection"));
            return;
        };
        self.search = Some(SearchState {
            query: query.clone(),
            items: Vec::new(),
            loading: true,
            cursor: 0,
            scroll: 0,
            selected_ids: HashSet::new(),
            visual_anchor: None,
        });
        self.preview_target_id = None;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match api.search_files(&query, None).await {
                Ok(page) => {
                    let _ = tx.send(AppEvent::SearchLoaded {
                        query,
                        items: page.items,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::SearchFailed {
                        query,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn create_item(&mut self, name: String, mime: &'static str) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let parent_id = self.active_tab().current_folder_id().to_string();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match api.create_item(&parent_id, &name, mime).await {
                Ok(created) => {
                    let _ = tx.send(AppEvent::MutationDone {
                        toast: format!("Created \"{}\"", created.name),
                        refresh_folders: vec![parent_id],
                        last_trashed: None,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::MutationFailed(format!("Create failed: {err:#}")));
                }
            }
        });
    }

    fn rename_item(&mut self, file_id: String, new_name: String) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let parent_id = self.active_tab().current_folder_id().to_string();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match api.rename_file(&file_id, &new_name).await {
                Ok(renamed) => {
                    let _ = tx.send(AppEvent::MutationDone {
                        toast: format!("Renamed to \"{}\"", renamed.name),
                        refresh_folders: vec![parent_id],
                        last_trashed: None,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::MutationFailed(format!("Rename failed: {err:#}")));
                }
            }
        });
    }

    fn toggle_star_selected(&mut self) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let targets = self.target_items();
        if targets.is_empty() {
            return;
        }
        let target_star = !targets[0].starred;
        let parent_id = self.active_tab().current_folder_id().to_string();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut ok = 0usize;
            for item in &targets {
                if api.set_starred(&item.id, target_star).await.is_ok() {
                    ok += 1;
                }
            }
            let verb = if target_star { "Starred" } else { "Unstarred" };
            let _ = tx.send(AppEvent::MutationDone {
                toast: format!("{verb} {ok} item{}", if ok == 1 { "" } else { "s" }),
                refresh_folders: vec![parent_id, DriveRoot::Starred.virtual_id().to_string()],
                last_trashed: None,
            });
        });
    }

    fn trash_selected(&mut self) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let targets = self.target_items();
        if targets.is_empty() {
            return;
        }
        let parent_id = self.active_tab().current_folder_id().to_string();
        let tx = self.tx.clone();
        self.clear_selection();

        tokio::spawn(async move {
            let mut trashed = Vec::new();
            for item in targets {
                match api.set_trashed(&item.id, true).await {
                    Ok(_) => trashed.push((item.id, item.name)),
                    Err(err) => {
                        let _ = tx.send(AppEvent::MutationFailed(format!(
                            "Trash failed for {}: {err:#}",
                            item.name
                        )));
                        return;
                    }
                }
            }
            let count = trashed.len();
            let _ = tx.send(AppEvent::MutationDone {
                toast: format!(
                    "Moved {count} item{} to Trash (press u to undo)",
                    if count == 1 { "" } else { "s" }
                ),
                refresh_folders: vec![parent_id, ROOT_TRASH_ID.to_string()],
                last_trashed: Some(trashed),
            });
        });
    }

    fn undo_or_restore_trash(&mut self) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let to_restore: Vec<(String, String)> =
            if self.active_root == DriveRoot::Trash && self.search.is_none() {
                self.target_items()
                    .into_iter()
                    .map(|i| (i.id, i.name))
                    .collect()
            } else {
                std::mem::take(&mut self.last_trashed)
            };

        if to_restore.is_empty() {
            self.footer.toast = Some(Toast::info("Nothing to undo or restore"));
            return;
        }
        let cur_fid = self.active_tab().current_folder_id().to_string();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut ok = 0usize;
            for (id, _) in &to_restore {
                if api.set_trashed(id, false).await.is_ok() {
                    ok += 1;
                }
            }
            let _ = tx.send(AppEvent::MutationDone {
                toast: format!(
                    "Restored {ok} item{} from Trash",
                    if ok == 1 { "" } else { "s" }
                ),
                refresh_folders: vec![
                    cur_fid,
                    ROOT_TRASH_ID.to_string(),
                    ROOT_MY_DRIVE_ID.to_string(),
                ],
                last_trashed: None,
            });
        });
    }

    fn paste_clipboard(&mut self) {
        if self.search.is_some() || !self.can_create_in_current_folder() {
            self.footer.toast = Some(Toast::warning("Navigate to a target folder before pasting"));
            return;
        }
        let Some(clip) = self.clipboard.take() else {
            self.footer.toast = Some(Toast::info("Clipboard is empty (y copy, x cut)"));
            return;
        };
        let Some(api) = self.api.clone() else {
            return;
        };
        let dest_parent = self.active_tab().current_folder_id().to_string();
        let kind = match clip.mode {
            ClipboardMode::Yank => TaskKind::Copy,
            ClipboardMode::Cut => TaskKind::Move,
        };
        let count = clip.items.len();
        let task_id = self.push_task(
            kind,
            format!("{count} item{}", if count == 1 { "" } else { "s" }),
            format!(
                "into {}",
                self.active_tab()
                    .stack
                    .last()
                    .map(|s| s.name.as_str())
                    .unwrap_or("folder")
            ),
        );
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let mut done = 0usize;
            for item in &clip.items {
                let res = match clip.mode {
                    ClipboardMode::Cut => api
                        .move_file(&item.id, &item.parents, &dest_parent)
                        .await
                        .map(|_| ()),
                    ClipboardMode::Yank => {
                        if item.is_folder() {
                            Err(anyhow::anyhow!(
                                "Google Drive API cannot directly copy folders (use Cut/Move `x` instead)"
                            ))
                        } else {
                            api.copy_file(&item.id, &dest_parent, None)
                                .await
                                .map(|_| ())
                        }
                    }
                };
                if let Err(err) = res {
                    let _ = tx.send(AppEvent::TaskFailed {
                        task_id,
                        error: format!("{}: {err:#}", item.name),
                    });
                    return;
                }
                done += 1;
                let pct = ((done * 100) / count.max(1)) as u8;
                let _ = tx.send(AppEvent::TaskProgress {
                    task_id,
                    pct: Some(pct),
                });
            }
            let verb = match clip.mode {
                ClipboardMode::Yank => "Copied",
                ClipboardMode::Cut => "Moved",
            };
            let _ = tx.send(AppEvent::TaskFinished {
                task_id,
                toast: format!("{verb} {done} item{}", if done == 1 { "" } else { "s" }),
                refresh_folder: Some(dest_parent),
            });
        });
    }

    fn start_download_flow(&mut self) {
        let targets = self.target_items();
        if targets.is_empty() {
            return;
        }
        // Single Google Workspace file: offer interactive export format picker first!
        if targets.len() == 1 && targets[0].is_google_workspace() {
            let opts = targets[0].export_options();
            if !opts.is_empty() {
                let default_ext = if targets[0].is_google_doc() {
                    self.config.export_formats.docs.clone()
                } else if targets[0].is_google_sheet() {
                    self.config.export_formats.sheets.clone()
                } else if targets[0].is_google_slide() {
                    self.config.export_formats.slides.clone()
                } else {
                    "pdf".to_string()
                };
                self.export_picker.open_for(
                    targets[0].name.clone(),
                    vec![targets[0].id.clone()],
                    opts,
                    &default_ext,
                );
                return;
            }
        }

        let item_ids: Vec<String> = targets.iter().map(|i| i.id.clone()).collect();
        let default_dir = self.config.effective_download_dir();
        let label = if item_ids.len() == 1 {
            format!("Download \"{}\"", targets[0].name)
        } else {
            format!("Download {} items", item_ids.len())
        };
        self.prompt_modal.open_prompt(
            PromptKind::DownloadDir {
                item_ids,
                export_override: None,
            },
            label,
            "Destination directory (~ and Tab completion supported):",
            &default_dir.to_string_lossy(),
            "~/Downloads",
        );
    }

    fn enqueue_downloads(
        &mut self,
        item_ids: Vec<String>,
        dest_dir: PathBuf,
        export_override: Option<(String, String)>,
    ) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let items: Vec<DriveItem> = item_ids
            .iter()
            .filter_map(|id| {
                self.cache.get_item(id).cloned().or_else(|| {
                    self.search
                        .as_ref()
                        .and_then(|s| s.items.iter().find(|i| i.id == *id).cloned())
                })
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let defaults = self.config.export_formats.clone();
        let label = if items.len() == 1 {
            items[0].name.clone()
        } else {
            format!("{} items", items.len())
        };
        let task_id = self.push_task(
            TaskKind::Download,
            label.clone(),
            dest_dir.display().to_string(),
        );
        let tx = self.tx.clone();
        self.clear_selection();

        tokio::spawn(async move {
            let res = download_items_recursive(
                &api,
                &items,
                &dest_dir,
                export_override.as_ref(),
                &defaults,
                &tx,
                task_id,
            )
            .await;
            match res {
                Ok(count) => {
                    let _ = tx.send(AppEvent::TaskFinished {
                        task_id,
                        toast: format!(
                            "Downloaded {count} file{} to {}",
                            if count == 1 { "" } else { "s" },
                            dest_dir.display()
                        ),
                        refresh_folder: None,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::TaskFailed {
                        task_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn enqueue_uploads(&mut self, local_paths: Vec<PathBuf>) {
        let Some(api) = self.api.clone() else {
            return;
        };
        if local_paths.is_empty() {
            return;
        }
        let parent_id = self.active_tab().current_folder_id().to_string();
        let label = if local_paths.len() == 1 {
            local_paths[0]
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| local_paths[0].display().to_string())
        } else {
            format!("{} local items", local_paths.len())
        };
        let task_id = self.push_task(
            TaskKind::Upload,
            label,
            format!(
                "to {}",
                self.active_tab()
                    .stack
                    .last()
                    .map(|s| s.name.as_str())
                    .unwrap_or("My Drive")
            ),
        );
        let tx = self.tx.clone();

        tokio::spawn(async move {
            match upload_paths_recursive(&api, &parent_id, &local_paths, &tx, task_id).await {
                Ok(count) => {
                    let _ = tx.send(AppEvent::TaskFinished {
                        task_id,
                        toast: format!(
                            "Uploaded {count} file{}",
                            if count == 1 { "" } else { "s" }
                        ),
                        refresh_folder: Some(parent_id),
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::TaskFailed {
                        task_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    async fn edit_item_externally(
        &mut self,
        item: &DriveItem,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> Result<()> {
        if item.is_folder() || item.is_google_workspace() {
            self.footer.toast = Some(Toast::warning(
                "Only regular files can be edited in editor (press O for Google Docs/Sheets/Slides)",
            ));
            return Ok(());
        }
        let Some(api) = self.api.clone() else {
            self.footer.toast = Some(Toast::warning("Editing requires an online connection"));
            return Ok(());
        };

        let eff_id = item.effective_id().to_string();
        let orig_modified: Option<DateTime<Utc>> = item.modified_time;
        let bytes = match api.download_bytes(&eff_id, None).await {
            Ok(b) => b,
            Err(err) => {
                self.footer.toast =
                    Some(Toast::error(format!("Download for edit failed: {err:#}")));
                return Ok(());
            }
        };

        let before_hash = sha256_hex(&bytes);
        let safe_name = item.name.replace('/', "_");
        let local_path = self
            .paths
            .edit_tmp_dir
            .join(format!("{}_{}", eff_id, safe_name));
        fs::create_dir_all(&self.paths.edit_tmp_dir)?;
        fs::write(&local_path, &bytes)?;

        // Clear Kitty graphics & disable mouse capture before suspending TUI
        {
            let mut stdout = io::stdout();
            let _ = delete_kitty_images(&mut stdout);
            let _ = execute!(stdout, DisableMouseCapture);
            self.kitty_transmitted.clear();
            self.kitty_has_placement = false;
        }

        let editor = self.config.effective_editor();
        let edit_res = run_external_editor(&local_path, Some(&editor));
        let _ = execute!(io::stdout(), EnableMouseCapture);
        terminal.clear()?;

        if let Err(err) = edit_res {
            self.footer.toast = Some(Toast::error(format!("Editor error: {err:#}")));
            return Ok(());
        }

        let after_bytes = fs::read(&local_path)?;
        let after_hash = sha256_hex(&after_bytes);
        if after_hash == before_hash {
            let _ = fs::remove_file(&local_path);
            self.footer.toast = Some(Toast::info("No changes made"));
            return Ok(());
        }

        // Conflict check against remote modifiedTime before uploading back
        let remote_changed = match api.get_file(&eff_id).await {
            Ok(fresh) => fresh.modified_time != orig_modified,
            Err(_) => false,
        };

        let mime = if item.mime_type.is_empty() {
            guess_mime_from_path(&local_path).to_string()
        } else {
            item.mime_type.clone()
        };

        if remote_changed {
            let parent_id = item
                .parents
                .first()
                .cloned()
                .unwrap_or_else(|| self.active_tab().current_folder_id().to_string());
            self.confirm_modal.open_edit_conflict(
                eff_id,
                item.name.clone(),
                parent_id,
                mime,
                local_path,
            );
            return Ok(());
        }

        self.spawn_edit_sync_upload(eff_id, item.name.clone(), mime, local_path);
        Ok(())
    }

    fn spawn_edit_sync_upload(
        &mut self,
        file_id: String,
        file_name: String,
        mime: String,
        local_path: PathBuf,
    ) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let parent_id = self.active_tab().current_folder_id().to_string();
        let task_id = self.push_task(
            TaskKind::EditSync,
            file_name.clone(),
            "uploading revision".into(),
        );
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let res = async {
                let data = tokio::fs::read(&local_path).await?;
                api.update_file_content(&file_id, data, &mime).await?;
                let _ = tokio::fs::remove_file(&local_path).await;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            match res {
                Ok(()) => {
                    let _ = tx.send(AppEvent::TaskFinished {
                        task_id,
                        toast: format!("Synced edits for \"{file_name}\" to Drive"),
                        refresh_folder: Some(parent_id),
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::TaskFailed {
                        task_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn handle_confirm_action(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::None | ConfirmAction::Cancel => {}
            ConfirmAction::ConfirmDelete(items) => {
                let Some(api) = self.api.clone() else {
                    return;
                };
                let cur_fid = self.active_tab().current_folder_id().to_string();
                let count = items.len();
                let task_id = self.push_task(
                    TaskKind::Delete,
                    format!("{count} item{}", if count == 1 { "" } else { "s" }),
                    "permanent delete".into(),
                );
                let tx = self.tx.clone();
                self.clear_selection();

                tokio::spawn(async move {
                    for (idx, (id, name)) in items.iter().enumerate() {
                        if let Err(err) = api.delete_permanently(id).await {
                            let _ = tx.send(AppEvent::TaskFailed {
                                task_id,
                                error: format!("{name}: {err:#}"),
                            });
                            return;
                        }
                        let pct = (((idx + 1) * 100) / count.max(1)) as u8;
                        let _ = tx.send(AppEvent::TaskProgress {
                            task_id,
                            pct: Some(pct),
                        });
                    }
                    let _ = tx.send(AppEvent::TaskFinished {
                        task_id,
                        toast: format!(
                            "Permanently deleted {count} item{}",
                            if count == 1 { "" } else { "s" }
                        ),
                        refresh_folder: Some(cur_fid),
                    });
                });
            }
            ConfirmAction::ConflictOverwrite {
                file_id,
                file_name,
                mime_type,
                local_path,
            } => {
                self.spawn_edit_sync_upload(file_id, file_name, mime_type, local_path);
            }
            ConfirmAction::ConflictSaveCopy {
                parent_id,
                file_name,
                local_path,
            } => {
                let Some(api) = self.api.clone() else {
                    return;
                };
                let copy_name = format!("conflict-copy-{file_name}");
                let task_id = self.push_task(
                    TaskKind::Upload,
                    copy_name.clone(),
                    "saving conflict copy".into(),
                );
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    match api
                        .upload_file(&parent_id, &local_path, Some(&copy_name), |_| {})
                        .await
                    {
                        Ok(_) => {
                            let _ = tokio::fs::remove_file(&local_path).await;
                            let _ = tx.send(AppEvent::TaskFinished {
                                task_id,
                                toast: format!("Uploaded conflict copy \"{copy_name}\""),
                                refresh_folder: Some(parent_id),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::TaskFailed {
                                task_id,
                                error: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Sharing & Permissions
    // -----------------------------------------------------------------------

    fn open_sharing_modal(&mut self, item: &DriveItem) {
        self.sharing_modal.open_for(item);
        self.reload_permissions(item.id.clone());
    }

    fn reload_permissions(&self, file_id: String) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match api.list_permissions(&file_id).await {
                Ok(permissions) => {
                    let _ = tx.send(AppEvent::PermissionsLoaded {
                        file_id,
                        permissions,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::PermissionsFailed {
                        file_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    fn handle_sharing_action(&mut self, action: SharingAction) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let tx = self.tx.clone();
        match action {
            SharingAction::None | SharingAction::Close => {}
            SharingAction::CopyLink(url) => {
                self.copy_text_toast(&url, "Copied sharing link");
            }
            SharingAction::AddCollaborator {
                file_id,
                email,
                role,
                notify,
            } => {
                tokio::spawn(async move {
                    match api
                        .create_permission(&file_id, "user", &role, Some(&email), notify)
                        .await
                    {
                        Ok(_) => match api.list_permissions(&file_id).await {
                            Ok(permissions) => {
                                let _ = tx.send(AppEvent::PermissionsLoaded {
                                    file_id,
                                    permissions,
                                });
                            }
                            Err(err) => {
                                let _ = tx.send(AppEvent::PermissionsFailed {
                                    file_id,
                                    error: format!("{err:#}"),
                                });
                            }
                        },
                        Err(err) => {
                            let _ = tx.send(AppEvent::PermissionsFailed {
                                file_id,
                                error: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
            SharingAction::CycleRole {
                file_id,
                permission_id,
                next_role,
            } => {
                tokio::spawn(async move {
                    match api
                        .update_permission(&file_id, &permission_id, &next_role)
                        .await
                    {
                        Ok(_) => {
                            if let Ok(permissions) = api.list_permissions(&file_id).await {
                                let _ = tx.send(AppEvent::PermissionsLoaded {
                                    file_id,
                                    permissions,
                                });
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::PermissionsFailed {
                                file_id,
                                error: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
            SharingAction::RemovePermission {
                file_id,
                permission_id,
            } => {
                tokio::spawn(async move {
                    match api.delete_permission(&file_id, &permission_id).await {
                        Ok(()) => {
                            if let Ok(permissions) = api.list_permissions(&file_id).await {
                                let _ = tx.send(AppEvent::PermissionsLoaded {
                                    file_id,
                                    permissions,
                                });
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::PermissionsFailed {
                                file_id,
                                error: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
            SharingAction::CycleAnyoneLink {
                file_id,
                current_anyone_perm_id,
                next_role,
            } => {
                tokio::spawn(async move {
                    let res = match (current_anyone_perm_id, next_role) {
                        (None, Some(role)) => api
                            .create_permission(&file_id, "anyone", &role, None, false)
                            .await
                            .map(|_| ()),
                        (Some(pid), Some(role)) => api
                            .update_permission(&file_id, &pid, &role)
                            .await
                            .map(|_| ()),
                        (Some(pid), None) => api.delete_permission(&file_id, &pid).await,
                        (None, None) => Ok(()),
                    };
                    match res {
                        Ok(()) => {
                            if let Ok(permissions) = api.list_permissions(&file_id).await {
                                let _ = tx.send(AppEvent::PermissionsLoaded {
                                    file_id,
                                    permissions,
                                });
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(AppEvent::PermissionsFailed {
                                file_id,
                                error: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Jump-to-Parent (`gf` & `--open <id>`)
    // -----------------------------------------------------------------------

    fn jump_to_parent_of(&mut self, item: &DriveItem) {
        let Some(parent_id) = item.parents.first().cloned() else {
            self.footer.toast = Some(Toast::info("Item has no parent folder"));
            return;
        };
        let Some(api) = self.api.clone() else {
            return;
        };
        let target_file_id = item.id.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let parent_name = api
                .get_file(&parent_id)
                .await
                .map(|f| f.name)
                .unwrap_or_else(|_| "Folder".to_string());
            let _ = tx.send(AppEvent::JumpToParentReady {
                parent_id,
                parent_name,
                target_file_id,
            });
        });
    }

    fn jump_to_file_id(&mut self, file_id: String) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Ok(item) = api.get_file(&file_id).await {
                if item.is_folder() {
                    let _ = tx.send(AppEvent::JumpToParentReady {
                        parent_id: item.id,
                        parent_name: item.name,
                        target_file_id: String::new(),
                    });
                } else if let Some(pid) = item.parents.first().cloned() {
                    let pname = api
                        .get_file(&pid)
                        .await
                        .map(|f| f.name)
                        .unwrap_or_else(|_| "Folder".to_string());
                    let _ = tx.send(AppEvent::JumpToParentReady {
                        parent_id: pid,
                        parent_name: pname,
                        target_file_id: item.id,
                    });
                }
            }
        });
    }

    // -----------------------------------------------------------------------
    // OAuth Login Wizard
    // -----------------------------------------------------------------------

    fn open_login_wizard(&mut self) {
        self.cancel_login_task();
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let has_secret = secret_path.exists();
        self.login_modal
            .open_for_state(has_secret, Some(&secret_path.to_string_lossy()));
        if has_secret {
            self.spawn_login_session();
        }
    }

    fn cancel_login_task(&mut self) {
        if let Some(handle) = self.login_task.take() {
            handle.abort();
        }
        self.login_manual_tx = None;
    }

    fn spawn_login_session(&mut self) {
        self.cancel_login_task();
        let secret_path = self.config.resolved_client_secret_path(&self.paths);
        let token_file = self.paths.token_file.clone();
        let port = self.config.oauth_port;
        let scopes = vec![SCOPE_DRIVE.to_string()];
        let tx = self.tx.clone();
        let (manual_tx, manual_rx) = oneshot::channel();
        self.login_manual_tx = Some(manual_tx);

        self.login_task = Some(tokio::spawn(async move {
            match start_login_session("drive-dash", &secret_path, &token_file, port, &scopes).await
            {
                Ok(session) => {
                    let _ = tx.send(AppEvent::LoginSessionReady {
                        auth_url: session.auth_url().to_string(),
                        ssh_tunnel_cmd: session.ssh_tunnel_cmd().to_string(),
                        port: session.port(),
                    });
                    match session.wait_and_complete_with_manual(manual_rx).await {
                        Ok(_) => {
                            let _ = tx.send(AppEvent::LoginSucceeded);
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

    fn handle_login_action(&mut self, action: LoginModalAction) {
        match action {
            LoginModalAction::None => {}
            LoginModalAction::Close => self.cancel_login_task(),
            LoginModalAction::BackToCredentials => self.cancel_login_task(),
            LoginModalAction::RestartSession => self.spawn_login_session(),
            LoginModalAction::SavePairAndStart {
                client_id,
                client_secret,
            } => match save_client_credentials_from_pair(
                &self.paths.auth,
                &client_id,
                &client_secret,
            ) {
                Ok(saved) => {
                    self.config.client_secret_path = Some(saved);
                    let _ = self.config.save(&self.config_path);
                    self.login_modal.enter_step_authorize();
                    self.spawn_login_session();
                }
                Err(err) => self.login_modal.error = Some(format!("{err:#}")),
            },
            LoginModalAction::SaveJsonAndStart(raw) => {
                match save_client_credentials_from_json(&self.paths.auth, &raw) {
                    Ok((saved, _)) => {
                        self.config.client_secret_path = Some(saved);
                        let _ = self.config.save(&self.config_path);
                        self.login_modal.enter_step_authorize();
                        self.spawn_login_session();
                    }
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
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
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
                }
            }
            LoginModalAction::SubmitRedirect(raw) => {
                if let Some(tx) = self.login_manual_tx.take() {
                    let _ = tx.send(raw);
                } else {
                    self.login_modal.error =
                        Some("OAuth session expired — press C-r to restart".to_string());
                }
            }
            LoginModalAction::CopyAuthUrl(_) => {}
            LoginModalAction::OpenAuthUrl(url) => {
                match open_url(&url, self.config.open_command.as_deref()) {
                    OpenUrlStatus::Opened { .. } => {
                        self.login_modal.status_note =
                            Some("Opened browser — complete sign-in there".to_string());
                    }
                    OpenUrlStatus::Fallback { .. } => {
                        let _ = copy_to_clipboard(&url);
                        self.login_modal.status_note =
                            Some("No local browser — copied Sign-In URL to clipboard".to_string());
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Async Event Handling
    // -----------------------------------------------------------------------

    fn handle_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::FolderLoaded {
                folder_id,
                items,
                next_page_token,
                append,
            } => {
                self.loading_folders.remove(&folder_id);
                self.folder_errors.remove(&folder_id);
                if append {
                    self.cache
                        .append_folder(&folder_id, items.clone(), next_page_token);
                } else {
                    self.cache
                        .set_folder(folder_id.clone(), items.clone(), next_page_token);
                }
                self.last_sync_at = Some(Instant::now());
                if self.cache.data.about.is_none() {
                    self.fetch_about();
                }

                // Update preview pane if we are currently previewing this folder
                if let Some(cur_item) = self.current_item() {
                    if cur_item.is_folder() && cur_item.effective_id() == folder_id {
                        let mut sorted = items;
                        sort_items(&mut sorted, self.sort);
                        self.preview_content = PreviewContent::Folder {
                            items: sorted,
                            loading: false,
                        };
                    }
                }
            }
            AppEvent::FolderLoadFailed { folder_id, error } => {
                self.loading_folders.remove(&folder_id);
                self.folder_errors.insert(folder_id.clone(), error.clone());
                if self.active_tab().current_folder_id() == folder_id {
                    self.footer.toast = Some(Toast::error(error.clone()));
                }
                if let Some(cur_item) = self.current_item() {
                    if cur_item.is_folder() && cur_item.effective_id() == folder_id {
                        self.preview_content = PreviewContent::Error(error);
                    }
                }
            }
            AppEvent::AboutLoaded(about) => {
                self.about_loading = false;
                self.cache.data.about = Some(about);
            }
            AppEvent::SearchLoaded { query, items } => {
                for item in &items {
                    self.cache.upsert_item(item.clone());
                }
                if let Some(ref mut s) = self.search {
                    if s.query == query {
                        s.items = items;
                        s.loading = false;
                        s.cursor = 0;
                        s.scroll = 0;
                        self.preview_target_id = None;
                    }
                }
            }
            AppEvent::SearchFailed { query, error } => {
                if let Some(ref mut s) = self.search {
                    if s.query == query {
                        s.loading = false;
                    }
                }
                self.footer.toast = Some(Toast::error(format!("Search failed: {error}")));
            }
            AppEvent::PreviewTextLoaded {
                file_id,
                lines,
                truncated,
                kind_hint,
            } => {
                if self.preview_target_id.as_deref() == Some(file_id.as_str()) {
                    self.preview_content = PreviewContent::Text {
                        lines,
                        truncated,
                        kind_hint,
                    };
                }
            }
            AppEvent::PreviewImageLoaded {
                file_id,
                cache_key,
                png_bytes,
                width,
                height,
                caption,
            } => {
                let image_id = self.transmit_kitty_png(&cache_key, &png_bytes, width, height);
                if self.preview_target_id.as_deref() == Some(file_id.as_str()) {
                    self.preview_content = PreviewContent::Image {
                        image_id,
                        width,
                        height,
                        caption,
                    };
                }
            }
            AppEvent::PreviewFailed { file_id, error } => {
                if self.preview_target_id.as_deref() == Some(file_id.as_str()) {
                    self.preview_content = PreviewContent::Error(error);
                }
            }
            AppEvent::ViewerLoaded { lines } => {
                if self.viewer_modal.open {
                    self.viewer_modal.set_content(lines);
                }
            }
            AppEvent::PermissionsLoaded {
                file_id,
                permissions,
            } => {
                if self.sharing_modal.open && self.sharing_modal.file_id == file_id {
                    self.sharing_modal.set_permissions(permissions);
                }
            }
            AppEvent::PermissionsFailed { file_id, error } => {
                if self.sharing_modal.open && self.sharing_modal.file_id == file_id {
                    self.sharing_modal.loading = false;
                    self.sharing_modal.error = Some(error);
                }
            }
            AppEvent::MutationDone {
                toast,
                refresh_folders,
                last_trashed,
            } => {
                if let Some(trashed) = last_trashed {
                    self.last_trashed = trashed;
                }
                self.footer.toast = Some(Toast::success(toast));
                for fid in refresh_folders {
                    self.cache.invalidate_folder(&fid);
                    self.fetch_folder(fid, true);
                }
                self.preview_target_id = None;
            }
            AppEvent::MutationFailed(err) => {
                self.footer.toast = Some(Toast::error(err));
            }
            AppEvent::TaskProgress { task_id, pct } => {
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    t.status = TaskStatus::Running { progress_pct: pct };
                }
            }
            AppEvent::TaskFinished {
                task_id,
                toast,
                refresh_folder,
            } => {
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    t.status = TaskStatus::Done;
                }
                self.footer.toast = Some(Toast::success(toast));
                if let Some(fid) = refresh_folder {
                    self.cache.invalidate_folder(&fid);
                    self.fetch_folder(fid, true);
                }
            }
            AppEvent::TaskFailed { task_id, error } => {
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    t.status = TaskStatus::Failed(error.clone());
                }
                self.footer.toast = Some(Toast::error(format!("Task failed: {error}")));
            }
            AppEvent::JumpToParentReady {
                parent_id,
                parent_name,
                target_file_id,
            } => {
                self.search = None;
                self.active_root = DriveRoot::MyDrive;
                let tab = self.active_tab_mut();
                if parent_id == ROOT_MY_DRIVE_ID {
                    tab.stack = vec![BreadcrumbSegment {
                        id: ROOT_MY_DRIVE_ID.to_string(),
                        name: DriveRoot::MyDrive.full_label().to_string(),
                    }];
                } else {
                    tab.stack = vec![
                        BreadcrumbSegment {
                            id: ROOT_MY_DRIVE_ID.to_string(),
                            name: DriveRoot::MyDrive.full_label().to_string(),
                        },
                        BreadcrumbSegment {
                            id: parent_id.clone(),
                            name: parent_name,
                        },
                    ];
                }
                if !target_file_id.is_empty() {
                    tab.cursor_by_folder
                        .insert(parent_id.clone(), target_file_id);
                }
                self.preview_target_id = None;
                self.fetch_folder(parent_id, true);
            }
            AppEvent::LoginSessionReady {
                auth_url,
                ssh_tunnel_cmd,
                port,
            } => {
                self.login_modal.set_waiting(auth_url, ssh_tunnel_cmd, port);
            }
            AppEvent::LoginSucceeded => {
                self.cancel_login_task();
                let secret_path = self.config.resolved_client_secret_path(&self.paths);
                match TokenManager::load(&secret_path, &self.paths.token_file) {
                    Ok(tm) => {
                        self.api = Some(DriveApi::new(tm));
                        self.offline = false;
                        self.login_modal.close();
                        self.footer.toast = Some(Toast::success(
                            "Signed in to Google Drive (shared with gmail-dash)",
                        ));
                        self.fetch_about();
                        self.fetch_current_folder(true);
                    }
                    Err(err) => {
                        self.login_modal.error =
                            Some(format!("Failed to load saved token: {err:#}"));
                    }
                }
            }
            AppEvent::LoginFailed(err) => {
                self.login_modal.error = Some(err);
            }
            AppEvent::AgyPanesLoaded(panes) => {
                self.agy_modal.set_live_panes(panes);
            }
            AppEvent::AgyModelsLoaded(models) => {
                self.agy_modal.set_models(models);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Recursive Transfer Helpers & Pure Utilities
// ---------------------------------------------------------------------------

fn format_preview_text(item: &DriveItem, raw: &str) -> (Vec<String>, String) {
    if item.is_google_sheet() || item.extension_lower().as_deref() == Some("csv") {
        (format_csv_preview(raw, 200), "CSV Table".to_string())
    } else if item.is_google_doc() {
        (
            raw.lines().take(300).map(ToString::to_string).collect(),
            "Google Doc (Markdown)".to_string(),
        )
    } else {
        (
            raw.lines().take(300).map(ToString::to_string).collect(),
            item.kind_label().to_string(),
        )
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("{:x}", digest)
}

fn resolve_workspace_export(
    item: &DriveItem,
    override_opt: Option<&(String, String)>,
    defaults: &crate::config::ExportFormatDefaults,
) -> Option<(String, String)> {
    if !item.is_google_workspace() {
        return None;
    }
    if let Some(ov) = override_opt {
        return Some(ov.clone());
    }
    let opts = item.export_options();
    if opts.is_empty() {
        return None;
    }
    let preferred_ext = if item.is_google_doc() {
        defaults.docs.as_str()
    } else if item.is_google_sheet() {
        defaults.sheets.as_str()
    } else if item.is_google_slide() {
        defaults.slides.as_str()
    } else {
        opts[0].ext
    };
    let chosen = opts
        .iter()
        .find(|o| o.ext.eq_ignore_ascii_case(preferred_ext))
        .unwrap_or(&opts[0]);
    Some((chosen.ext.to_string(), chosen.mime_type.to_string()))
}

fn download_items_recursive<'a>(
    api: &'a DriveApi,
    items: &'a [DriveItem],
    dest_dir: &'a Path,
    export_override: Option<&'a (String, String)>,
    defaults: &'a crate::config::ExportFormatDefaults,
    tx: &'a mpsc::UnboundedSender<AppEvent>,
    task_id: u64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<usize>> + Send + 'a>> {
    Box::pin(async move {
        tokio::fs::create_dir_all(dest_dir).await?;
        let mut downloaded = 0usize;

        for item in items {
            let safe_name = item.name.replace('/', "_");
            if item.is_folder() {
                let sub_dir = dest_dir.join(&safe_name);
                let page = api.list_folder(item.effective_id(), None).await?;
                downloaded += download_items_recursive(
                    api,
                    &page.items,
                    &sub_dir,
                    None,
                    defaults,
                    tx,
                    task_id,
                )
                .await?;
            } else {
                let export = resolve_workspace_export(item, export_override, defaults);
                let (file_name, export_mime) = match export {
                    Some((ext, mime)) => {
                        let fname = if safe_name.to_ascii_lowercase().ends_with(&format!(".{ext}"))
                        {
                            safe_name
                        } else {
                            format!("{safe_name}.{ext}")
                        };
                        (fname, Some(mime))
                    }
                    None => (safe_name, None),
                };
                let dest_path = dest_dir.join(file_name);
                api.download_to_path(
                    item.effective_id(),
                    export_mime.as_deref(),
                    item.size,
                    &dest_path,
                    |pct| {
                        let _ = tx.send(AppEvent::TaskProgress { task_id, pct });
                    },
                )
                .await?;
                downloaded += 1;
            }
        }
        Ok(downloaded)
    })
}

fn upload_paths_recursive<'a>(
    api: &'a DriveApi,
    parent_id: &'a str,
    paths: &'a [PathBuf],
    tx: &'a mpsc::UnboundedSender<AppEvent>,
    task_id: u64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<usize>> + Send + 'a>> {
    Box::pin(async move {
        let mut uploaded = 0usize;
        for path in paths {
            if path.is_dir() {
                let dir_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Folder");
                let created = api.create_item(parent_id, dir_name, MIME_FOLDER).await?;
                let mut children = Vec::new();
                let mut rd = tokio::fs::read_dir(path).await?;
                while let Some(entry) = rd.next_entry().await? {
                    children.push(entry.path());
                }
                uploaded +=
                    upload_paths_recursive(api, &created.id, &children, tx, task_id).await?;
            } else if path.is_file() {
                api.upload_file(parent_id, path, None, |pct| {
                    let _ = tx.send(AppEvent::TaskProgress { task_id, pct });
                })
                .await?;
                uploaded += 1;
            }
        }
        Ok(uploaded)
    })
}

fn is_gdocs_supported_item(item: &DriveItem) -> bool {
    matches!(item.effective_mime(), MIME_DOC | MIME_SHEET)
}

fn gdocs_dash_args_for_item(
    item: &DriveItem,
    account: Option<&str>,
    offline: bool,
) -> Option<Vec<String>> {
    let flag = match item.effective_mime() {
        MIME_DOC => "--doc",
        MIME_SHEET => "--sheet",
        _ => return None,
    };
    let mut args = vec![flag.to_string(), item.effective_id().to_string()];
    if let Some(acct) = account.filter(|s| !s.trim().is_empty()) {
        args.push("--account".to_string());
        args.push(acct.to_string());
    }
    if offline {
        args.push("--offline".to_string());
    }
    Some(args)
}

fn resolve_gdocs_dash_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("gdocs-dash");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local").join("bin").join("gdocs-dash");
        if local_bin.is_file() {
            return local_bin;
        }
    }
    PathBuf::from("gdocs-dash")
}

fn resolve_kmux_binary() -> PathBuf {
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local").join("bin").join("kmux");
        if local_bin.is_file() {
            return local_bin;
        }
    }
    PathBuf::from("kmux")
}

fn build_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Navigation & Miller Columns",
            vec![
                HelpEntry::new("j / k, ↓ / ↑", "Move cursor down / up"),
                HelpEntry::new("h / l, ← / →", "Parent folder / Enter folder or open file"),
                HelpEntry::new(
                    "↵ / o",
                    "Enter folder, open Doc/Sheet in gdocs-dash in-place, or view file",
                ),
                HelpEntry::new(
                    "O",
                    "Open Doc/Sheet in new kmux tab (or Link Picker inside File Viewer)",
                ),
                HelpEntry::new("B", "Open highlighted item in browser"),
                HelpEntry::new("gg / G", "Jump to top / bottom of current list"),
                HelpEntry::new("C-d / C-u", "Half-page down / up"),
                HelpEntry::new("J / K, PgDn/PgUp", "Scroll right-hand preview pane"),
                HelpEntry::new("1-6, Tab / S-Tab", "Switch persistent root tabs"),
                HelpEntry::new(
                    "gm / gs / gd",
                    "Jump to My Drive / Shared with me / Shared Drives",
                ),
                HelpEntry::new("g* / gr / gt", "Jump to Starred / Recent / Trash"),
                HelpEntry::new("gf", "Jump to selected item's parent folder"),
            ],
        ),
        HelpSection::new(
            "File Operations & Transfers",
            vec![
                HelpEntry::new(
                    "s",
                    "Download selected (export format picker for Docs/Sheets/Slides)",
                ),
                HelpEntry::new(
                    "U",
                    "Upload local file/folder (Tab complete, C-f visual picker)",
                ),
                HelpEntry::new(
                    "e",
                    "Edit non-Workspace file in editor with conflict-checked sync-back",
                ),
                HelpEntry::new(
                    "a",
                    "Create new folder (/ suffix), empty file, or Google Doc/Sheet/Slides",
                ),
                HelpEntry::new("r", "Rename highlighted item"),
                HelpEntry::new(
                    "y / x / p",
                    "Yank (copy) / Cut (move) / Paste into current folder",
                ),
                HelpEntry::new("*", "Toggle Starred on selected items"),
                HelpEntry::new(
                    "d / u",
                    "Move to Trash (instant) / Undo or Restore from Trash",
                ),
                HelpEntry::new("D", "Permanently delete (with confirmation)"),
            ],
        ),
        HelpSection::new(
            "Selection, Search, Sharing & Utilities",
            vec![
                HelpEntry::new(
                    "Space / v / C-a",
                    "Toggle select / Visual range / Select all",
                ),
                HelpEntry::new("f / /", "Live local filter / Global Google Drive search"),
                HelpEntry::new(
                    "S / ,",
                    "Open sort menu (Name, Modified, Size, Type, Reverse)",
                ),
                HelpEntry::new(
                    "i / P",
                    "File Inspector modal / Sharing & Permissions modal",
                ),
                HelpEntry::new(
                    "cc / cn / ci",
                    "Copy Drive link / filename / file ID (OSC 52)",
                ),
                HelpEntry::new("w", "Background Tasks queue modal"),
                HelpEntry::new(
                    "q / Q",
                    "Open ✦ AI launcher (agy in kmux split / tab) for selected item(s) or Viewer",
                ),
                HelpEntry::new("z", "Toggle 2-column / 3-column (parent) layout"),
                HelpEntry::new(
                    "R / L / ? / Esc",
                    "Refresh / Google Sign-In / Help / Clear or Exit (Esc→r Restart)",
                ),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MIME_DOC, MIME_SHEET};

    #[test]
    fn exit_code_and_pin_icon_match_suite_conventions() {
        assert_eq!(PIN_ICON_DRIVE, "\u{f02b6}");
        assert_eq!(exit_code_for(AppExit::Quit), 0);
        assert_eq!(exit_code_for(AppExit::Restart), EXIT_CODE_RESTART);
        assert_eq!(EXIT_CODE_RESTART, 75);
    }

    #[test]
    fn gdocs_dash_args_handle_docs_sheets_shortcuts_and_account() {
        let doc = DriveItem {
            id: "doc-1".into(),
            name: "Spec".into(),
            mime_type: MIME_DOC.into(),
            ..Default::default()
        };
        assert_eq!(
            gdocs_dash_args_for_item(&doc, Some("work"), true),
            Some(vec![
                "--doc".into(),
                "doc-1".into(),
                "--account".into(),
                "work".into(),
                "--offline".into(),
            ])
        );

        let sheet = DriveItem {
            id: "sheet-9".into(),
            name: "Budget".into(),
            mime_type: MIME_SHEET.into(),
            ..Default::default()
        };
        assert_eq!(
            gdocs_dash_args_for_item(&sheet, None, false),
            Some(vec!["--sheet".into(), "sheet-9".into()])
        );

        let folder = DriveItem {
            id: "fld-1".into(),
            name: "Docs".into(),
            mime_type: MIME_FOLDER.into(),
            ..Default::default()
        };
        assert_eq!(gdocs_dash_args_for_item(&folder, None, false), None);
    }

    #[test]
    fn resolve_workspace_export_uses_defaults_and_overrides() {
        let doc = DriveItem {
            id: "d1".into(),
            name: "Spec".into(),
            mime_type: MIME_DOC.into(),
            ..Default::default()
        };
        let sheet = DriveItem {
            id: "s1".into(),
            name: "Budget".into(),
            mime_type: MIME_SHEET.into(),
            ..Default::default()
        };
        let defaults = crate::config::ExportFormatDefaults::default();
        assert_eq!(
            resolve_workspace_export(&doc, None, &defaults),
            Some(("pdf".into(), "application/pdf".into()))
        );
        assert_eq!(
            resolve_workspace_export(&sheet, None, &defaults).map(|(e, _)| e),
            Some("xlsx".into())
        );
        let ov = ("md".to_string(), "text/markdown".to_string());
        assert_eq!(
            resolve_workspace_export(&doc, Some(&ov), &defaults),
            Some(ov)
        );
    }
}
