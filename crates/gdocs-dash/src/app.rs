//! Main async application controller, event loop, background workers, and terminal lifecycle.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseEvent, MouseEventKind,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use dash_auth::{
    expand_tilde, save_client_credentials_from_json, save_client_credentials_from_pair,
    start_login_session, ClientCredentials, TokenManager,
};
use dash_ui::ai::{
    discover_live_agy_panes, execute_agy_launch, fetch_agy_models, resume_agy_conversation_in_kmux,
    spawn_agy_stream, AgyModalAction, AgyModalState, AgyModelEntry, AgyRunConfig, AgyStreamEvent,
    AgyTarget, LiveAgyPane, DEFAULT_FAST_MODEL,
};
use dash_ui::cross_dash::{
    build_target_args, classify_cross_dash_url, resolve_sibling_binary, spawn_in_kmux_tab,
    CrossDashTarget,
};
use dash_ui::focus::FocusState;
use dash_ui::footer::{DynamicFooter, FooterModel, KeyHint, Toast};
use dash_ui::modals::{
    open_url, DiscardAction, DiscardModal, ExitAction, ExitModal, HelpEntry, HelpModal,
    HelpSection, LinkItem, LinkPickerAction, LinkPickerModal, OpenUrlStatus, EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, copy_to_clipboard,
    delete_kitty_images, editor_supports_plus_line, emit_osc8_overlay_with_cursor, is_kmux_managed,
    is_submit_key, is_vim_like_editor, normalize_kitty_key_event, pop_kitty_keyboard_flags,
    push_kitty_keyboard_flags, query_terminal_cell_size, resolve_editor_cmd, restore_terminal,
    run_editor_foreground, set_pin_icon, set_window_title, HyperlinkRegistry,
};
use dash_ui::theme::{self, ThemeMode, ThemeWatcher};
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Borders, Widget};
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};

use crate::ai::{
    build_dashboard_agy_context, build_doc_ai_prompt, build_sheet_ai_prompt, AiComposerAction,
    AiComposerKind, AiComposerModal, AiThread, AiTurn,
};
use crate::api::docs::{DocsClient, DocsWriteError};
use crate::api::drive::DriveClient;
use crate::api::sheets::SheetsClient;
use crate::cache::GdocsCache;
use crate::cli::{parse_workspace_target, LaunchTarget, TargetHint};
use crate::config::{AppPaths, Config};
use crate::docs::ast::{DocBlock, ParsedDocument};
use crate::docs::diff_ot::{
    build_surgical_batch_requests, compute_post_save_paragraphs, reanchor_paragraphs_to_tab,
    reanchor_table_ops_to_tab, rebase_edits_against_remote, EditableParagraph, RebaseOutcome,
    TableStructuralOp,
};
use crate::docs::editor::{DocEditorAction, DocEditorMode, DocEditorState, DocFlushBatch};
use crate::docs::markdown_sync::{
    align_markdown_to_editable_paragraphs, diff_markdown_to_batch_requests, export_tab_to_markdown,
    markdown_to_initial_doc_requests, sanitize_tab_filename, ExportedTabMarkdown,
};
use crate::model::doc::GoogleDocument;
use crate::model::sheet::{GoogleSpreadsheet, GridData};
use crate::model::{
    format_relative_time, CommentBaseFilter, DashboardTab, DriveAbout, DriveCapabilities,
    DriveComment, DriveFile, DrivePermission, DriveUser, FileKind, TriageGroup, TypeFilter,
    MIME_GOOGLE_DOC, MIME_GOOGLE_SHEET,
};
use crate::sheets::a1::{
    encode_tsv_rfc4180, format_cell_a1, parse_goto_target, parse_tsv_rfc4180, GotoTarget,
};
use crate::sheets::batch::SheetPendingBatch;
use crate::sheets::editor::{CellCommitMove, CellEditorAction};
use crate::sheets::grid::{WorkbookState, SHEET_CHUNK_ROWS, SHEET_MAX_COLS};
use crate::state::{AppState, RestartViewState, SheetCursorMemory};
use crate::ui::comments::{
    AiSidebarContext, CommentComposerModal, CommentFilterModal, CommentFilterModalAction,
    CommentModalAction, CommentModalKind, CommentPostPickerAction, CommentPostPickerModal,
    ConfirmActionModal, ConfirmModalOutcome, EditablePost, PendingConfirmAction,
};
use crate::ui::dashboard::{
    build_triage_rows, compute_file_attention, compute_tab_counts, render_dashboard, DashboardRow,
    DashboardView, TabCounts,
};
use crate::ui::doc_page::{
    render_doc_page, DocPageState, DocPaneMode, DocVisualMode, OutlineModalAction,
    VisibleInlineImage,
};
use crate::ui::images::{
    cropped_png_b64, decode_and_normalize_png, encode_kitty_delete_id,
    encode_kitty_transmit_png_chunked, encode_kitty_virtual_placement,
    encode_kitty_zoom_transmit_and_place, kitty_images_enabled, ImageZoomModal, LoadedDocImage,
    ZoomRenderPayload, ZOOM_KITTY_IMAGE_ID,
};
use crate::ui::login::{AuthSessionStatus, LoginModal, LoginModalAction, LoginStep};
use crate::ui::modals::{
    ApiErrorModal, ApiErrorModalAction, CellNoteModal, CellNoteModalAction, ConflictAction,
    ConflictModal, CreateFieldFocus, CreateFileModal, CreateModalAction, DropdownPickerAction,
    DropdownPickerModal, HyperlinkModal, HyperlinkModalAction, InsertTableModal,
    InsertTableModalAction, PromptPurpose, SheetFormatAction, SheetFormatMenuModal, SheetTabEntry,
    SheetTableMenuAction, SheetTableMenuModal, SheetTabsModal, SheetTabsModalAction, SnoozeModal,
    SnoozeModalAction, TableMenuAction, TableMenuModal, TextPromptAction, TextPromptModal,
};
use crate::ui::sharing::{ShareFocus, SharingAction, SharingModal};
use crate::ui::sheet_page::{render_sheet_page, SheetPageState, SheetPaneMode};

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
    // Always reset DECSCUSR cursor shape and OSC 12 cursor color!
    let _ = stdout.write_all(b"\x1b[0 q\x1b]112\x07");
    let _ = delete_kitty_images(&mut stdout);
    match exit {
        AppExit::Quit => {
            let _ = clear_terminal_badges_on_quit(&mut stdout);
        }
        AppExit::Restart => {
            let _ = clear_terminal_badges_on_restart(&mut stdout);
        }
    }
    let _ = stdout.flush();
    let _ = restore_terminal();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorAppearance {
    Default,
    ModalInsertBar,
    EditInsertGreen,
    EditNormalPeach,
    EditVisualBlue,
}

fn emit_cursor_appearance(stdout: &mut io::Stdout, appearance: CursorAppearance) {
    let seq: &[u8] = match appearance {
        CursorAppearance::EditInsertGreen => b"\x1b[6 q\x1b]12;#a6e3a1\x07",
        CursorAppearance::EditNormalPeach => b"\x1b[2 q\x1b]12;#fab387\x07",
        CursorAppearance::EditVisualBlue => b"\x1b[2 q\x1b]12;#89b4fa\x07",
        CursorAppearance::ModalInsertBar => b"\x1b[6 q\x1b]112\x07",
        CursorAppearance::Default => b"\x1b[2 q\x1b]112\x07",
    };
    let _ = stdout.write_all(seq);
}

#[derive(Debug, Clone)]
struct PendingExternalEditor {
    file_id: String,
    active_tab: usize,
    cursor_block_idx: usize,
}

#[derive(Debug, Clone)]
struct PendingExternalSheetEditor {
    file_id: String,
    sheet_idx: usize,
    cursor_row: usize,
    cursor_col: usize,
}

#[derive(Debug, Clone)]
enum ActiveView {
    Dashboard,
    Doc(Box<DocPageState>),
    Sheet(Box<SheetPageState>),
}

#[derive(Debug, Clone)]
struct ApiClients {
    drive: DriveClient,
    docs: DocsClient,
    sheets: SheetsClient,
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
    StarUpdateFailed {
        file_id: String,
        revert_starred: bool,
        error: String,
    },
    FileCreated {
        file: DriveFile,
        warning: Option<String>,
    },
    DirectFileLoaded {
        res: Result<DriveFile, String>,
        gid: Option<i64>,
        doc_tab_id: Option<String>,
    },
    DocLoaded {
        file: DriveFile,
        doc: Box<GoogleDocument>,
        raw_bytes: Vec<u8>,
    },
    /// Lightweight `revisionId` probe confirmed the locally cached document is already in sync!
    DocUpToDate {
        file_id: String,
        silent: bool,
    },
    SheetLoaded {
        file: DriveFile,
        sheet: Box<GoogleSpreadsheet>,
        raw_bytes: Vec<u8>,
        gid: Option<i64>,
    },
    SheetChunkLoaded {
        spreadsheet_id: String,
        sheet_id: i64,
        requested_end_row: usize,
        data: GridData,
    },
    SheetChunkFailed {
        spreadsheet_id: String,
        error: String,
    },
    CommentMutated {
        file_id: String,
        message: String,
    },
    DocSaved {
        file_id: String,
        batch_id: u64,
        doc: Box<GoogleDocument>,
        raw_bytes: Vec<u8>,
        rebased: bool,
    },
    /// Zero-extra-roundtrip fast save when `batchUpdate` returned `requiredRevisionId` and
    /// post-save UTF-16 indices were computed deterministically without needing `documents.get`!
    DocSavedFast {
        file_id: String,
        batch_id: u64,
        tab_idx: usize,
        new_revision_id: String,
        committed_paragraphs: Vec<EditableParagraph>,
        rebased: bool,
    },
    DocBatchFailed {
        file_id: String,
        batch_id: u64,
        error: String,
    },
    DocConflict {
        file_id: String,
        batch_id: u64,
        snippets: Vec<String>,
        remote_doc: Box<GoogleDocument>,
        raw_bytes: Vec<u8>,
    },
    SheetSaved {
        file_id: String,
        reload_needed: bool,
    },
    SheetBatchFailed {
        file_id: String,
        batch: Box<SheetPendingBatch>,
        error: String,
    },
    ImageLoaded {
        object_id: String,
        png_bytes: Vec<u8>,
        width_px: u32,
        height_px: u32,
    },
    PermissionsLoaded {
        file_id: String,
        permissions: Vec<DrivePermission>,
    },
    PermissionMutated {
        file_id: String,
        message: String,
    },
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
    AgyPanesLoaded(Vec<LiveAgyPane>),
    AgyModelsLoaded(Vec<AgyModelEntry>),
    AiStreamUpdate {
        doc_id: String,
        thread_id: String,
        event: AgyStreamEvent,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscardTarget {
    CreateModal,
    SharingModal,
    CommentModal,
    AiComposerModal,
    TextPrompt,
    HyperlinkModal,
    CellNoteModal,
}

pub struct App {
    config: Config,
    config_path: PathBuf,
    paths: AppPaths,
    state: AppState,
    cache: GdocsCache,
    clients: Option<ApiClients>,
    offline: bool,
    poll_interval: Duration,

    active_view: ActiveView,
    pending_target: Option<LaunchTarget>,
    pending_doc_tab_id: Option<String>,
    single_file_mode: bool,

    // Dashboard state
    rows: Vec<DashboardRow>,
    cursor: usize,
    scroll: usize,
    marked_ids: HashSet<String>,
    snooze_target_ids: Vec<String>,
    search_active: bool,
    search_input: ViInput,
    active_search_query: Option<String>,
    hydrated_comment_ids: HashSet<String>,
    pending_g_chord: bool,

    // In-page search bar (shared by DocPage & SheetPage) + Sheet Go-To (`:`) bar
    page_search_active: bool,
    page_search_input: ViInput,
    sheet_goto_active: bool,
    sheet_goto_input: ViInput,

    // Modals & chrome
    create_modal: CreateFileModal,
    snooze_modal: SnoozeModal,
    comment_modal: CommentComposerModal,
    ai_composer: AiComposerModal,
    agy_modal: AgyModalState,
    focused_ai_thread_id: Option<String>,
    ai_stream_tasks: HashMap<String, tokio::task::JoinHandle<()>>,
    pending_agy_editor: bool,
    comment_filter_modal: CommentFilterModal,
    post_picker_modal: CommentPostPickerModal,
    confirm_modal: ConfirmActionModal,
    text_prompt: TextPromptModal,
    hyperlink_modal: HyperlinkModal,
    hyperlink_target_is_sheet: bool,
    table_menu_modal: TableMenuModal,
    insert_table_modal: InsertTableModal,
    sheet_tabs_modal: SheetTabsModal,
    dropdown_picker_modal: DropdownPickerModal,
    sheet_format_modal: SheetFormatMenuModal,
    sheet_table_modal: SheetTableMenuModal,
    cell_note_modal: CellNoteModal,
    pending_external_editor: Option<PendingExternalEditor>,
    pending_external_sheet_editor: Option<PendingExternalSheetEditor>,
    pending_external_after_load: Option<String>,
    pending_cross_dash: Option<(String, PathBuf, Vec<String>, String)>,
    conflict_modal: ConflictModal,
    api_error_modal: ApiErrorModal,
    discard_modal: DiscardModal,
    discard_target: Option<DiscardTarget>,
    last_open_attempt: Option<(DriveFile, Option<i64>)>,
    pending_conflict_doc: Option<(GoogleDocument, Vec<u8>)>,
    sharing_modal: SharingModal,
    image_zoom_modal: ImageZoomModal,
    loaded_images: HashMap<String, LoadedDocImage>,
    next_kitty_image_id: u32,
    last_zoom_payload: Option<ZoomRenderPayload>,
    link_picker: LinkPickerModal,
    login_modal: LoginModal,
    help_modal: HelpModal,
    exit_modal: ExitModal,
    footer: FooterModel,
    hyperlinks: HyperlinkRegistry,
    theme_watcher: ThemeWatcher,
    focus: FocusState,
    last_cursor_appearance: CursorAppearance,
    last_term_width: u16,
    last_cursor_move: Instant,
    blink_ticks: usize,

    // Async messaging
    bg_tx: mpsc::UnboundedSender<BgEvent>,
    bg_rx: mpsc::UnboundedReceiver<BgEvent>,
    login_cancel_tx: Option<oneshot::Sender<()>>,
    login_manual_tx: Option<oneshot::Sender<String>>,
    in_flight: usize,
    last_poll: Instant,
    last_sync_at: Option<DateTime<Utc>>,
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
        let mut state = AppState::load(&paths.state_file);
        let cache = GdocsCache::load(
            paths.metadata_cache_file.clone(),
            paths.docs_cache_dir.clone(),
            paths.sheets_cache_dir.clone(),
            paths.image_cache_dir.clone(),
            config.cache_max_mb,
        );

        let (bg_tx, bg_rx) = mpsc::unbounded_channel();
        let clients = if offline {
            None
        } else {
            Self::try_build_clients(&config, &paths).ok()
        };

        // Restore active view state saved across `Esc -> r` or `SIGUSR1` live restart.
        let mut single_file_mode = launch_target.is_some();
        let mut resolved_launch = launch_target;
        if let Some(restore) = state.restart_restore.take() {
            let _ = state.save(&paths.state_file);
            if let Some(tab_idx) = restore.doc_tab_idx {
                state.doc_tabs.insert(restore.file_id.clone(), tab_idx);
            }
            if let Some(line) = restore.doc_cursor_line {
                state.doc_cursors.insert(restore.file_id.clone(), line);
            }
            if let Some(gid) = restore.sheet_gid {
                state.sheet_cursors.insert(
                    restore.file_id.clone(),
                    SheetCursorMemory {
                        sheet_id: gid,
                        row: restore.sheet_row.unwrap_or(0),
                        col: restore.sheet_col.unwrap_or(0),
                    },
                );
            }
            if let Some(ref mut lt) = resolved_launch {
                if lt.file_id == restore.file_id {
                    // Saved restart tab/gid overrides the original CLI URL `?tab=` / `#gid=`!
                    lt.doc_tab_id = None;
                    if let Some(gid) = restore.sheet_gid {
                        lt.gid = Some(gid);
                    }
                }
            } else {
                single_file_mode = restore.single_file_mode;
                resolved_launch = Some(LaunchTarget {
                    file_id: restore.file_id,
                    hint: match restore.kind {
                        FileKind::Doc => TargetHint::Doc,
                        FileKind::Sheet => TargetHint::Sheet,
                    },
                    gid: restore.sheet_gid,
                    doc_tab_id: None,
                });
            }
        }

        let mut app = Self {
            config,
            config_path,
            paths,
            state,
            cache,
            clients,
            offline,
            poll_interval: Duration::from_secs(poll_interval_secs),
            active_view: ActiveView::Dashboard,
            pending_target: resolved_launch,
            pending_doc_tab_id: None,
            single_file_mode,
            rows: Vec::new(),
            cursor: 0,
            scroll: 0,
            marked_ids: HashSet::new(),
            snooze_target_ids: Vec::new(),
            search_active: false,
            search_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Filter or paste Google Doc/Sheet URL or ID..."),
            active_search_query: None,
            hydrated_comment_ids: HashSet::new(),
            pending_g_chord: false,
            page_search_active: false,
            page_search_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Search in document / sheet..."),
            sheet_goto_active: false,
            sheet_goto_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Go to cell / range / tab (e.g. C34, A1:D10, 'Tab'!B2, 42)..."),
            create_modal: CreateFileModal::default(),
            snooze_modal: SnoozeModal::default(),
            comment_modal: CommentComposerModal::default(),
            ai_composer: AiComposerModal::default(),
            agy_modal: AgyModalState::default(),
            focused_ai_thread_id: None,
            ai_stream_tasks: HashMap::new(),
            pending_agy_editor: false,
            comment_filter_modal: CommentFilterModal::default(),
            post_picker_modal: CommentPostPickerModal::default(),
            confirm_modal: ConfirmActionModal::default(),
            text_prompt: TextPromptModal::default(),
            hyperlink_modal: HyperlinkModal::default(),
            hyperlink_target_is_sheet: false,
            table_menu_modal: TableMenuModal::default(),
            insert_table_modal: InsertTableModal::default(),
            sheet_tabs_modal: SheetTabsModal::default(),
            dropdown_picker_modal: DropdownPickerModal::default(),
            sheet_format_modal: SheetFormatMenuModal::default(),
            sheet_table_modal: SheetTableMenuModal::default(),
            cell_note_modal: CellNoteModal::default(),
            pending_external_editor: None,
            pending_external_sheet_editor: None,
            pending_external_after_load: None,
            pending_cross_dash: None,
            conflict_modal: ConflictModal::default(),
            api_error_modal: ApiErrorModal::default(),
            discard_modal: DiscardModal::default(),
            discard_target: None,
            last_open_attempt: None,
            pending_conflict_doc: None,
            sharing_modal: SharingModal::default(),
            image_zoom_modal: ImageZoomModal::default(),
            loaded_images: HashMap::new(),
            next_kitty_image_id: 1,
            last_zoom_payload: None,
            link_picker: LinkPickerModal::default(),
            login_modal: LoginModal::default(),
            help_modal: HelpModal::new(dashboard_help_sections()),
            exit_modal: ExitModal::for_app("gdocs-dash"),
            footer: FooterModel::default(),
            hyperlinks: HyperlinkRegistry::new(),
            theme_watcher: ThemeWatcher::new(),
            focus: FocusState::new(),
            last_cursor_appearance: CursorAppearance::Default,
            last_term_width: 120,
            last_cursor_move: Instant::now(),
            blink_ticks: 0,
            bg_tx,
            bg_rx,
            login_cancel_tx: None,
            login_manual_tx: None,
            in_flight: 0,
            last_poll: Instant::now(),
            last_sync_at: None,
        };

        app.rebuild_dashboard_rows();
        Ok(app)
    }

    fn try_build_clients(config: &Config, paths: &AppPaths) -> Result<ApiClients> {
        let secret_path = config.resolved_client_secret_path(paths);
        if !secret_path.exists() || !paths.token_file.exists() {
            anyhow::bail!("OAuth credentials or token missing");
        }
        let tm = TokenManager::load(&secret_path, &paths.token_file)?;
        let drive = DriveClient::new(tm.clone())?;
        let http = drive.http_client().clone();
        let docs = DocsClient::new(http.clone(), tm.clone());
        let sheets = SheetsClient::new(http, tm);
        Ok(ApiClients {
            drive,
            docs,
            sheets,
        })
    }

    fn current_user(&self) -> Option<&DriveUser> {
        self.cache.data.about.as_ref().map(|a| &a.user)
    }

    pub async fn run(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        should_exit: Arc<AtomicBool>,
        should_restart: Arc<AtomicBool>,
    ) -> Result<AppExit> {
        let mut stdout = io::stdout();
        let _ = set_window_title(&mut stdout, "gdocs-dash");
        let _ = set_pin_icon(&mut stdout, PIN_ICON_GDOCS);

        if !self.offline && self.clients.is_none() {
            self.open_login_wizard();
        } else {
            self.bootstrap_initial_data();
        }

        let tick_rate = Duration::from_millis(80);
        let mut last_tick = Instant::now();

        loop {
            if should_restart.load(AtomicOrdering::Relaxed) {
                self.persist_on_exit(AppExit::Restart).await;
                return Ok(AppExit::Restart);
            }
            if should_exit.load(AtomicOrdering::Relaxed) {
                self.persist_on_exit(AppExit::Quit).await;
                return Ok(AppExit::Quit);
            }

            while let Ok(ev) = self.bg_rx.try_recv() {
                self.handle_bg_event(ev);
            }

            if last_tick.elapsed() >= tick_rate {
                last_tick = Instant::now();
                self.on_tick();
            }

            if let Some(ext_req) = self.pending_external_editor.take() {
                self.run_external_editor_roundtrip(terminal, ext_req).await;
            }
            if let Some(sheet_ext) = self.pending_external_sheet_editor.take() {
                self.run_external_sheet_editor_roundtrip(terminal, sheet_ext)
                    .await;
            }
            if self.pending_agy_editor {
                self.pending_agy_editor = false;
                self.run_agy_prompt_external_editor(terminal);
            }
            if let Some((bin_name, bin_path, args, fallback_url)) = self.pending_cross_dash.take() {
                self.run_cross_dash_handoff(terminal, &bin_name, &bin_path, &args, &fallback_url);
            }

            self.draw(terminal)?;

            let timeout = tick_rate.saturating_sub(last_tick.elapsed());
            if event::poll(timeout)? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        let key = normalize_kitty_key_event(key);
                        if let Some(exit) = self.handle_key(key) {
                            self.persist_on_exit(exit).await;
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

    fn has_active_save_in_flight(&self) -> bool {
        match &self.active_view {
            ActiveView::Sheet(s) => s.saving,
            ActiveView::Doc(d) => d.flush_state.in_flight.is_some(),
            ActiveView::Dashboard => false,
        }
    }

    async fn persist_on_exit(&mut self, exit: AppExit) {
        if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
        {
            self.spawn_flush_active_sheet();
        }
        if matches!(
            &self.active_view,
            ActiveView::Doc(d) if d.editor.as_ref().is_some_and(|ed| ed.dirty) && !d.flush_state.has_failed()
        ) {
            self.enqueue_and_dispatch_doc_flush(false, false);
        }
        // Await any in-flight Sheet or Doc flush (bounded at 5s) before exiting/restarting so
        // pending edits are not killed mid-HTTP request!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.has_active_save_in_flight() {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, self.bg_rx.recv()).await {
                Ok(Some(ev)) => self.handle_bg_event(ev),
                _ => break,
            }
        }
        self.save_active_page_cursor();
        self.state.restart_restore = match (exit, &self.active_view) {
            (AppExit::Restart, ActiveView::Doc(doc)) => Some(RestartViewState {
                file_id: doc.file.id.clone(),
                kind: FileKind::Doc,
                single_file_mode: self.single_file_mode,
                doc_tab_idx: Some(doc.active_tab),
                doc_cursor_line: Some(doc.cursor_line),
                sheet_gid: None,
                sheet_row: None,
                sheet_col: None,
            }),
            (AppExit::Restart, ActiveView::Sheet(sheet)) => Some(RestartViewState {
                file_id: sheet.file.id.clone(),
                kind: FileKind::Sheet,
                single_file_mode: self.single_file_mode,
                doc_tab_idx: None,
                doc_cursor_line: None,
                sheet_gid: sheet.workbook.active().map(|g| g.sheet_id),
                sheet_row: Some(sheet.cursor_row),
                sheet_col: Some(sheet.cursor_col),
            }),
            _ => None,
        };
        let _ = self.state.save(&self.paths.state_file);
        let _ = self.cache.save_metadata();
    }

    fn save_active_page_cursor(&mut self) {
        match &self.active_view {
            ActiveView::Doc(doc) => {
                self.state
                    .doc_cursors
                    .insert(doc.file.id.clone(), doc.cursor_line);
                self.state
                    .doc_tabs
                    .insert(doc.file.id.clone(), doc.active_tab);
            }
            ActiveView::Sheet(sheet) => {
                if let Some(grid) = sheet.workbook.active() {
                    self.state.sheet_cursors.insert(
                        sheet.file.id.clone(),
                        SheetCursorMemory {
                            sheet_id: grid.sheet_id,
                            row: sheet.cursor_row,
                            col: sheet.cursor_col,
                        },
                    );
                }
            }
            ActiveView::Dashboard => {}
        }
    }

    fn bootstrap_initial_data(&mut self) {
        if let Some(target) = self.pending_target.take() {
            self.open_launch_target(target);
        }

        if self.offline {
            if !self.single_file_mode {
                self.rebuild_dashboard_rows();
            }
            return;
        }

        if let Some(clients) = self.clients.clone() {
            let tx = self.bg_tx.clone();
            tokio::spawn(async move {
                let res = clients.drive.about().await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(BgEvent::AboutLoaded(res));
            });
        }
        // True single-file mode skips dashboard full-list syncs & background list hydration.
        if !self.single_file_mode {
            self.refresh_active_list();
        }
    }

    fn open_launch_target(&mut self, target: LaunchTarget) {
        self.pending_doc_tab_id = target.doc_tab_id.clone();
        if let Some(file) = self.cache.get_file(&target.file_id).cloned() {
            self.open_file(file, target.gid);
            return;
        }

        if self.offline {
            // Check if raw doc/sheet cache exists even without metadata entry
            if target.hint != TargetHint::Sheet {
                if let Some(bytes) = self.cache.read_doc_json(&target.file_id) {
                    if let Ok(doc) = serde_json::from_slice::<GoogleDocument>(&bytes) {
                        let synth =
                            synthetic_drive_file(&target.file_id, &doc.title, FileKind::Doc);
                        self.open_doc_with_payload(synth, doc);
                        return;
                    }
                }
            }
            if target.hint != TargetHint::Doc {
                if let Some(bytes) = self.cache.read_sheet_json(&target.file_id) {
                    if let Ok(ss) = serde_json::from_slice::<GoogleSpreadsheet>(&bytes) {
                        let synth = synthetic_drive_file(
                            &target.file_id,
                            &ss.properties.title,
                            FileKind::Sheet,
                        );
                        self.open_sheet_with_payload(synth, ss, target.gid);
                        return;
                    }
                }
            }
            self.toast_warning(format!(
                "File `{}` not found in offline cache",
                target.file_id
            ));
            return;
        }

        if let Some(clients) = self.clients.clone() {
            let tx = self.bg_tx.clone();
            let file_id = target.file_id;
            let gid = target.gid;
            let doc_tab_id = target.doc_tab_id;
            self.in_flight += 1;
            tokio::spawn(async move {
                let res = clients
                    .drive
                    .get_file(&file_id)
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(BgEvent::DirectFileLoaded {
                    res,
                    gid,
                    doc_tab_id,
                });
            });
        }
    }

    fn on_tick(&mut self) {
        self.blink_ticks = self.blink_ticks.wrapping_add(1);
        self.theme_watcher.poll();
        self.footer.prune_expired_toast();
        self.footer.syncing = self.in_flight > 0;
        if self.footer.syncing {
            self.footer.tick_spinner();
        }
        if self.login_modal.open {
            self.login_modal.tick();
        }
        if self.agy_modal.open {
            self.agy_modal.tick();
        }
        if self.state.prune_expired_snoozes(Utc::now()) {
            self.rebuild_dashboard_rows();
        }

        if !self.offline
            && !self.single_file_mode
            && !self.poll_interval.is_zero()
            && self.focus.is_focused
            && self.clients.is_some()
            && self.last_poll.elapsed() >= self.poll_interval
        {
            self.last_poll = Instant::now();
            self.spawn_changes_poll();
        }

        // Debounced idle auto-save (~3.5s) for Google Docs & Sheets editing (paused during modals/search/failed_batch)
        if !self.offline
            && self.clients.is_some()
            && !self.has_blocking_modal()
            && !self.page_search_active
        {
            let idle_ms = self.config.doc_autosave_ms.max(3500);
            let doc_due = matches!(
                &self.active_view,
                ActiveView::Doc(d) if !d.flush_state.has_failed()
                    && !d.flush_state.is_saving()
                    && d.editor.as_ref().is_some_and(|e| {
                        e.dirty
                            && e.last_edit_at.is_some_and(|t| {
                                t.elapsed() >= Duration::from_millis(idle_ms)
                            })
                    })
            );
            if doc_due {
                self.enqueue_and_dispatch_doc_flush(false, false);
            }

            let sheet_due = matches!(
                &self.active_view,
                ActiveView::Sheet(s) if s.failed_batch.is_none()
                    && !s.pending_batch.is_empty()
                    && !s.saving
                    && !s.cell_editor.open
                    && !self.sheet_goto_active
                    && s.last_edit_at.is_some_and(|t| {
                        t.elapsed() >= Duration::from_millis(self.config.sheet_autosave_ms)
                    })
            );
            if sheet_due {
                self.spawn_flush_active_sheet();
            }
        }
    }

    fn spawn_changes_poll(&mut self) {
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let existing_token = self.cache.data.changes_page_token.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let token = match existing_token {
                Some(t) => t,
                None => match clients.drive.get_changes_start_token().await {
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
            if let Ok(page) = clients.drive.list_changes(&token).await {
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
            return;
        }
        let Some(clients) = self.clients.clone() else {
            self.open_login_wizard();
            return;
        };
        let tab = self.state.active_tab;
        let search = self.active_search_query.clone();
        let cache_key = self.current_list_cache_key();
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients
                .drive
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
        if self.offline || self.single_file_mode {
            return;
        }
        let Some(clients) = self.clients.clone() else {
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
            let sem = Arc::new(tokio::sync::Semaphore::new(4));
            let mut handles = Vec::new();
            for file_id in to_fetch {
                let drive = clients.drive.clone();
                let tx = tx.clone();
                let sem = sem.clone();
                handles.push(tokio::spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    if let Ok(comments) = drive.list_comments(&file_id).await {
                        let _ = tx.send(BgEvent::CommentsLoaded { file_id, comments });
                    }
                }));
            }
            for h in handles {
                let _ = h.await;
            }
        });
    }

    fn compute_all_tab_counts(&self, now: DateTime<Utc>) -> [TabCounts; 4] {
        let me = self.current_user();
        let mut counts = [TabCounts::default(); 4];
        for (idx, tab) in DashboardTab::ALL.iter().enumerate() {
            if let Some(list) = self.cache.get_list(tab.cache_key()) {
                counts[idx] = compute_tab_counts(
                    &list.files,
                    self.state.type_filter,
                    &|id| self.cache.get_comments(id),
                    &self.state,
                    me,
                    now,
                );
            }
        }
        counts
    }

    fn active_live_filter(&self) -> Option<String> {
        if self.search_active {
            let s = self.search_input.text();
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        } else {
            self.active_search_query.clone()
        }
    }

    fn rebuild_dashboard_rows(&mut self) {
        let selected_id = self.selected_file().map(|f| f.id.clone());
        let selected_group = self
            .rows
            .get(self.cursor)
            .and_then(DashboardRow::collapsible_group);

        let live_filter = self.active_live_filter();
        let mut remote_match_ids: HashSet<String> = HashSet::new();
        let files: Vec<DriveFile> = if let Some(ref q) = self.active_search_query {
            // Only merge & preserve remote `fullText` matches when `live_filter` matches the
            // active remote query (so typing a new `/` query doesn't keep stale remote hits!).
            let matches_remote_q = live_filter
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(q.trim()));
            if matches_remote_q {
                let search_key = format!("search:{}", q.trim().to_ascii_lowercase());
                let mut merged: Vec<DriveFile> = self
                    .cache
                    .get_list(&search_key)
                    .map(|l| l.files.clone())
                    .unwrap_or_default();
                for f in &merged {
                    remote_match_ids.insert(f.id.clone());
                }
                let mut seen: HashSet<String> = remote_match_ids.clone();
                if let Some(tab_list) = self.cache.get_list(self.state.active_tab.cache_key()) {
                    for f in &tab_list.files {
                        if seen.insert(f.id.clone()) {
                            merged.push(f.clone());
                        }
                    }
                }
                merged
            } else {
                self.cache
                    .get_list(self.state.active_tab.cache_key())
                    .map(|l| l.files.clone())
                    .unwrap_or_default()
            }
        } else {
            self.cache
                .get_list(self.state.active_tab.cache_key())
                .map(|l| l.files.clone())
                .unwrap_or_default()
        };

        let now = Utc::now();
        let me = self.current_user().cloned();
        self.rows = build_triage_rows(
            &files,
            self.state.type_filter,
            live_filter.as_deref(),
            &remote_match_ids,
            &|id| self.cache.comment_summary(id),
            &|id| self.cache.get_comments(id),
            &self.state,
            me.as_ref(),
            now,
        );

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
        if let Some(grp) = selected_group {
            if let Some(pos) = self
                .rows
                .iter()
                .position(|r| r.collapsible_group() == Some(grp))
            {
                self.cursor = pos;
                return;
            }
        }
        self.cursor = self
            .rows
            .iter()
            .position(DashboardRow::is_selectable)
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
        let step = if delta >= 0 { 1 } else { -1 };
        let steps = delta.unsigned_abs().max(1);
        let mut idx = self.cursor as isize;
        let mut moved = 0usize;
        while moved < steps {
            let mut next = idx + step;
            let mut found = None;
            while next >= 0 && next < len {
                if self.rows[next as usize].is_selectable() {
                    found = Some(next);
                    break;
                }
                next += step;
            }
            if let Some(n) = found {
                idx = n;
                moved += 1;
            } else {
                break;
            }
        }
        self.cursor = idx as usize;
    }

    fn move_cursor_top(&mut self) {
        if let Some(pos) = self.rows.iter().position(DashboardRow::is_selectable) {
            self.cursor = pos;
        }
    }

    fn move_cursor_bottom(&mut self) {
        if let Some(pos) = self.rows.iter().rposition(DashboardRow::is_selectable) {
            self.cursor = pos;
        }
    }

    /// Jump to next (`forward = true`, `J`) or previous (`forward = false`, `K`) section header.
    fn jump_section(&mut self, forward: bool) {
        if self.rows.is_empty() {
            return;
        }
        // Collect selectable landing index for each section (header itself if collapsible, else first file in section)
        let mut stops: Vec<usize> = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            if let DashboardRow::GroupHeader { collapsible, .. } = row {
                if *collapsible {
                    stops.push(i);
                } else if let Some(first_file) = self
                    .rows
                    .iter()
                    .enumerate()
                    .skip(i + 1)
                    .take_while(|(_, r)| !matches!(r, DashboardRow::GroupHeader { .. }))
                    .find(|(_, r)| r.is_selectable())
                    .map(|(idx, _)| idx)
                {
                    stops.push(first_file);
                }
            }
        }
        if stops.is_empty() {
            return;
        }
        if forward {
            if let Some(&next) = stops.iter().find(|&&s| s > self.cursor) {
                self.cursor = next;
            } else {
                self.cursor = stops[0];
            }
        } else if let Some(&prev) = stops.iter().rev().find(|&&s| s < self.cursor) {
            self.cursor = prev;
        } else {
            self.cursor = *stops.last().unwrap();
        }
    }

    fn open_file(&mut self, file: DriveFile, gid: Option<i64>) {
        self.last_open_attempt = Some((file.clone(), gid));
        self.save_active_page_cursor();
        self.state.record_opened(&file.id);
        let me = self.current_user().cloned();
        let comments_copy = self.cache.get_comments(&file.id).map(|c| c.to_vec());
        self.state
            .mark_read(&file.id, comments_copy.as_deref(), me.as_ref(), Utc::now());
        let _ = self.state.save(&self.paths.state_file);

        let mut stdout = io::stdout();
        let _ = set_window_title(&mut stdout, &format!("{} {}", file.kind.glyph(), file.name));

        match file.kind {
            FileKind::Doc => {
                // Fast cached open if present — keep cached revision_id for ~150ms sync probe!
                let mut cached_rev: Option<String> = None;
                if let Some(bytes) = self.cache.read_doc_json(&file.id) {
                    if let Ok(doc) = serde_json::from_slice::<GoogleDocument>(&bytes) {
                        cached_rev = doc.revision_id.clone();
                        self.open_doc_with_payload(file.clone(), doc);
                    }
                } else if self.offline {
                    self.toast_warning(format!("Doc \"{}\" is not cached offline", file.name));
                    return;
                }
                if !self.offline {
                    self.spawn_fetch_doc(file, cached_rev, true);
                }
            }
            FileKind::Sheet => {
                if let Some(bytes) = self.cache.read_sheet_json(&file.id) {
                    if let Ok(ss) = serde_json::from_slice::<GoogleSpreadsheet>(&bytes) {
                        self.open_sheet_with_payload(file.clone(), ss, gid);
                    }
                } else if self.offline {
                    self.toast_warning(format!("Sheet \"{}\" is not cached offline", file.name));
                    return;
                }
                if !self.offline {
                    self.spawn_fetch_sheet(file, gid);
                }
            }
        }
    }

    fn open_doc_with_payload(&mut self, file: DriveFile, doc: GoogleDocument) {
        let mut stdout = io::stdout();
        let _ = set_window_title(&mut stdout, &format!("{} {}", file.kind.glyph(), file.name));

        let parsed = ParsedDocument::from_google_doc(&doc);
        let comments = self
            .cache
            .get_comments(&file.id)
            .map(|c| c.to_vec())
            .unwrap_or_default();
        let initial_line = self.state.doc_cursors.get(&file.id).copied().unwrap_or(0);
        let saved_tab_idx = self.state.doc_tabs.get(&file.id).copied();
        let requested_tab_id = self.pending_doc_tab_id.take();
        let mut page = DocPageState::new(
            file,
            parsed,
            comments,
            self.config.show_inline_suggestions,
            initial_line,
        );
        let me = self.current_user().cloned();
        if let Some(tab_id) = requested_tab_id {
            if let Some(idx) = page.doc.tabs.iter().position(|t| t.tab_id == tab_id) {
                if idx != page.active_tab {
                    page.switch_tab(idx, me.as_ref());
                }
            }
        } else if let Some(idx) = saved_tab_idx {
            if idx < page.doc.tabs.len() && idx != page.active_tab {
                page.switch_tab(idx, me.as_ref());
            }
        }
        // Restore saved cursor_line AFTER switching to the target tab so non-first tabs don't reset to line 0!
        if initial_line > 0 && !page.rendered.lines.is_empty() {
            page.cursor_line = initial_line.min(page.rendered.lines.len().saturating_sub(1));
            page.scroll = page.cursor_line.saturating_sub(4);
            page.clamp_cursor_to_selectable();
        }
        page.recompute_comment_views(me.as_ref());
        let doc_images: Vec<(String, Option<String>)> = page
            .doc
            .tabs
            .iter()
            .flat_map(|t| t.images.iter())
            .map(|img| (img.object_id.clone(), img.content_uri.clone()))
            .collect();
        self.help_modal = HelpModal::new(doc_help_sections());
        self.active_view = ActiveView::Doc(Box::new(page));
        self.hydrate_doc_images(doc_images);
    }

    fn hydrate_doc_images(&mut self, images: Vec<(String, Option<String>)>) {
        for (object_id, content_uri) in images {
            if self.loaded_images.contains_key(&object_id) {
                continue;
            }
            if let Some(raw) = self.cache.read_image(&object_id) {
                if let Ok((png_bytes, width_px, height_px)) = decode_and_normalize_png(&raw) {
                    let kitty_id = self.next_kitty_image_id;
                    self.next_kitty_image_id = self.next_kitty_image_id.wrapping_add(1).max(1);
                    self.loaded_images.insert(
                        object_id.clone(),
                        LoadedDocImage {
                            object_id,
                            kitty_id,
                            png_bytes,
                            width_px,
                            height_px,
                            transmitted: false,
                            virtual_placement: None,
                        },
                    );
                    continue;
                }
            }
            if self.offline {
                continue;
            }
            let Some(uri) = content_uri else {
                continue;
            };
            let Some(clients) = self.clients.clone() else {
                continue;
            };
            let cache = self.cache.clone();
            let tx = self.bg_tx.clone();
            tokio::spawn(async move {
                let http = clients.drive.http_client().clone();
                if let Ok(resp) = http.get(&uri).send().await {
                    if resp.status().is_success() {
                        if let Ok(bytes) = resp.bytes().await {
                            let raw = bytes.to_vec();
                            let _ = cache.write_image(&object_id, &raw);
                            if let Ok((png_bytes, width_px, height_px)) =
                                decode_and_normalize_png(&raw)
                            {
                                let _ = tx.send(BgEvent::ImageLoaded {
                                    object_id,
                                    png_bytes,
                                    width_px,
                                    height_px,
                                });
                            }
                        }
                    }
                }
            });
        }
    }

    fn open_sheet_with_payload(
        &mut self,
        file: DriveFile,
        ss: GoogleSpreadsheet,
        gid: Option<i64>,
    ) {
        let mut stdout = io::stdout();
        let _ = set_window_title(&mut stdout, &format!("{} {}", file.kind.glyph(), file.name));

        let saved = self.state.sheet_cursors.get(&file.id).cloned();
        let target_gid = gid.or_else(|| saved.as_ref().map(|s| s.sheet_id));
        let wb = WorkbookState::from_spreadsheet(&ss, target_gid);
        let comments = self
            .cache
            .get_comments(&file.id)
            .map(|c| c.to_vec())
            .unwrap_or_default();
        let (init_r, init_c) = saved.map(|s| (s.row, s.col)).unwrap_or((0, 0));
        let mut page = SheetPageState::new(
            file,
            wb,
            comments,
            self.config.sheet_wrap_cells,
            init_r,
            init_c,
        );
        let me = self.current_user().cloned();
        page.recompute_comment_views(me.as_ref());
        self.help_modal = HelpModal::new(sheet_help_sections());
        self.active_view = ActiveView::Sheet(Box::new(page));
        self.maybe_load_active_sheet_chunk();
    }

    fn spawn_fetch_doc(
        &mut self,
        file: DriveFile,
        cached_revision_id: Option<String>,
        silent_if_up_to_date: bool,
    ) {
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let file_id = file.id.clone();
        let comment_file_id = file.id.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            // Fast sync path (< 200ms): when we already have a cached doc with `revisionId`,
            // probe `GET /v1/documents/{id}?fields=revisionId` (~40 bytes) first and skip
            // downloading the multi-MB body if the revision matches!
            if let Some(cached_rev) = cached_revision_id.filter(|r| !r.is_empty()) {
                if let Ok(Some(remote_rev)) = clients.docs.get_revision_id(&file_id).await {
                    if remote_rev == cached_rev {
                        let _ = tx.send(BgEvent::DocUpToDate {
                            file_id,
                            silent: silent_if_up_to_date,
                        });
                        return;
                    }
                }
            }
            match clients.docs.get_document(&file_id).await {
                Ok((doc, raw_bytes)) => {
                    let _ = tx.send(BgEvent::DocLoaded {
                        file,
                        doc: Box::new(doc),
                        raw_bytes,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Failed to load Doc: {err:#}")));
                }
            }
        });
        self.spawn_fetch_file_comments(comment_file_id);
    }

    fn spawn_fetch_sheet(&mut self, file: DriveFile, gid: Option<i64>) {
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let file_id = file.id.clone();
        let comment_file_id = file.id.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients
                .sheets
                .get_spreadsheet_initial(&file_id, SHEET_CHUNK_ROWS, gid)
                .await
            {
                Ok((sheet, raw_bytes)) => {
                    let _ = tx.send(BgEvent::SheetLoaded {
                        file,
                        sheet: Box::new(sheet),
                        raw_bytes,
                        gid,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Failed to load Sheet: {err:#}")));
                }
            }
        });
        self.spawn_fetch_file_comments(comment_file_id);
    }

    fn spawn_fetch_file_comments(&mut self, file_id: String) {
        if self.offline || file_id.is_empty() {
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            if let Ok(comments) = clients.drive.list_comments(&file_id).await {
                let _ = tx.send(BgEvent::CommentsLoaded { file_id, comments });
            }
        });
    }

    fn maybe_load_active_sheet_chunk(&mut self) {
        if self.offline {
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let ActiveView::Sheet(sheet) = &mut self.active_view else {
            return;
        };
        if sheet.chunk_in_flight {
            return;
        }
        let Some(grid) = sheet.workbook.active() else {
            return;
        };
        let need_initial = !grid.has_loaded_initial;
        let need_more = grid.needs_more_rows(sheet.cursor_row + 30);
        if !need_initial && !need_more {
            return;
        }

        let start_row_1based = if need_initial {
            1
        } else {
            grid.loaded_rows + 1
        };
        let end_row_1based = (start_row_1based + SHEET_CHUNK_ROWS - 1).min(grid.total_rows);
        if start_row_1based > end_row_1based {
            return;
        }
        let max_cols = grid.total_cols.clamp(1, SHEET_MAX_COLS);
        let spreadsheet_id = sheet.workbook.spreadsheet_id.clone();
        let sheet_id = grid.sheet_id;
        let sheet_title = grid.title.clone();
        sheet.chunk_in_flight = true;

        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients
                .sheets
                .get_sheet_chunk(
                    &spreadsheet_id,
                    &sheet_title,
                    start_row_1based,
                    end_row_1based,
                    max_cols,
                )
                .await
            {
                Ok(data) => {
                    let _ = tx.send(BgEvent::SheetChunkLoaded {
                        spreadsheet_id,
                        sheet_id,
                        requested_end_row: end_row_1based,
                        data,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::SheetChunkFailed {
                        spreadsheet_id,
                        error: format!("Sheet chunk error: {err:#}"),
                    });
                }
            }
        });
    }

    fn return_to_dashboard(&mut self) {
        if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
        {
            self.spawn_flush_active_sheet();
        }
        self.save_active_page_cursor();
        let _ = self.state.save(&self.paths.state_file);
        self.single_file_mode = false;
        self.page_search_active = false;
        self.sheet_goto_active = false;
        self.focused_ai_thread_id = None;
        self.ai_composer.close();
        self.help_modal = HelpModal::new(dashboard_help_sections());
        self.active_view = ActiveView::Dashboard;
        let mut stdout = io::stdout();
        let _ = set_window_title(&mut stdout, "gdocs-dash");
        self.rebuild_dashboard_rows();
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
                if self.state.auto_wake_updated_files(&files, Utc::now()) {
                    let _ = self.state.save(&self.paths.state_file);
                }
                self.cache.set_list(cache_key, files, next_page_token);
                let _ = self.cache.save_metadata();
                self.last_sync_at = Some(Utc::now());
                self.rebuild_dashboard_rows();
                self.hydrate_top_comments();
            }
            BgEvent::ListError(err) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_error(err);
            }
            BgEvent::CommentsLoaded { file_id, comments } => {
                self.cache.set_comments(file_id.clone(), comments.clone());
                let _ = self.cache.save_metadata();
                let me = self.current_user().cloned();
                match &mut self.active_view {
                    ActiveView::Doc(doc) if doc.file.id == file_id => {
                        doc.set_comments(comments, me.as_ref());
                    }
                    ActiveView::Sheet(sheet) if sheet.file.id == file_id => {
                        sheet.set_comments(comments, me.as_ref());
                    }
                    ActiveView::Dashboard => self.rebuild_dashboard_rows(),
                    _ => {}
                }
            }
            BgEvent::FileUpdated(file) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.file.id == file.id {
                        doc.file.starred = file.starred;
                    }
                }
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.file.id == file.id {
                        sheet.file.starred = file.starred;
                    }
                }
                self.cache.upsert_file(file);
                let _ = self.cache.save_metadata();
                self.rebuild_dashboard_rows();
            }
            BgEvent::StarUpdateFailed {
                file_id,
                revert_starred,
                error,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.file.id == file_id {
                        doc.file.starred = revert_starred;
                    }
                }
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.file.id == file_id {
                        sheet.file.starred = revert_starred;
                    }
                }
                if let Some(mut existing) = self.cache.get_file(&file_id).cloned() {
                    existing.starred = revert_starred;
                    self.cache.upsert_file(existing);
                    self.rebuild_dashboard_rows();
                }
                self.toast_error(format!("Star update failed: {error}"));
            }
            BgEvent::FileCreated { file, warning } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let name = file.name.clone();
                self.cache.upsert_file(file.clone());
                if !self.single_file_mode {
                    self.refresh_active_list();
                }
                if let Some(warn) = warning {
                    self.toast_warning(warn);
                } else {
                    self.toast_success(format!("Created \"{name}\""));
                }
                self.open_file(file, None);
            }
            BgEvent::DirectFileLoaded {
                res: Ok(file),
                gid,
                doc_tab_id,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.pending_doc_tab_id = doc_tab_id;
                self.cache.upsert_file(file.clone());
                self.open_file(file, gid);
            }
            BgEvent::DirectFileLoaded { res: Err(err), .. } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_error(format!("Open failed: {err}"));
            }
            BgEvent::DocUpToDate { file_id, silent } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.last_sync_at = Some(Utc::now());
                if !silent {
                    self.toast_success("Document is up to date");
                }
                if self.pending_external_after_load.as_deref() == Some(file_id.as_str()) {
                    self.pending_external_after_load = None;
                    self.pending_external_editor = Some(PendingExternalEditor {
                        file_id,
                        active_tab: 0,
                        cursor_block_idx: 0,
                    });
                }
            }
            BgEvent::DocLoaded {
                file,
                doc,
                raw_bytes,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let _ = self.cache.write_doc_json(&file.id, &raw_bytes);
                let file_id = file.id.clone();
                let me = self.current_user().cloned();
                // If this exact Doc is ALREADY open (cache-then-network or `R` refresh), update
                // in-place preserving cursor, scroll, active tab, pane_mode, prose_width, folds,
                // comment_cfg, and search_query!
                let updated_in_place = if let ActiveView::Doc(page) = &mut self.active_view {
                    if page.file.id == file_id {
                        let parsed = ParsedDocument::from_google_doc(&doc);
                        let doc_images: Vec<(String, Option<String>)> = parsed
                            .tabs
                            .iter()
                            .flat_map(|t| t.images.iter())
                            .map(|img| (img.object_id.clone(), img.content_uri.clone()))
                            .collect();
                        page.file = file.clone();
                        page.doc = parsed;
                        if page.active_tab >= page.doc.tabs.len() {
                            page.active_tab = page.doc.tabs.len().saturating_sub(1);
                        }
                        page.recompute_all_tab_anchors();
                        page.invalidate_render_cache();
                        let mut dummy = HyperlinkRegistry::new();
                        page.re_render(page.last_render_width, me.as_ref(), &mut dummy);
                        Some(doc_images)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(doc_images) = updated_in_place {
                    self.hydrate_doc_images(doc_images);
                } else {
                    self.open_doc_with_payload(file, *doc);
                }
                if self.pending_external_after_load.as_deref() == Some(file_id.as_str()) {
                    self.pending_external_after_load = None;
                    self.pending_external_editor = Some(PendingExternalEditor {
                        file_id,
                        active_tab: 0,
                        cursor_block_idx: 0,
                    });
                }
            }
            BgEvent::SheetLoaded {
                file,
                sheet,
                raw_bytes,
                gid,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let _ = self.cache.write_sheet_json(&file.id, &raw_bytes);
                let me = self.current_user().cloned();
                let updated_in_place = if let ActiveView::Sheet(page) = &mut self.active_view {
                    if page.file.id == file.id {
                        page.update_workbook_in_place(
                            file.clone(),
                            *sheet.clone(),
                            gid,
                            me.as_ref(),
                        );
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if updated_in_place {
                    self.maybe_load_active_sheet_chunk();
                } else {
                    self.open_sheet_with_payload(file, *sheet, gid);
                }
            }
            BgEvent::SheetChunkLoaded {
                spreadsheet_id,
                sheet_id,
                requested_end_row,
                data,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let me = self.current_user().cloned();
                let mut should_continue_loading = false;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.workbook.spreadsheet_id == spreadsheet_id {
                        sheet.chunk_in_flight = false;
                        if let Some(grid) = sheet
                            .workbook
                            .sheets
                            .iter_mut()
                            .find(|g| g.sheet_id == sheet_id)
                        {
                            grid.apply_grid_data_for_range(&data, Some(requested_end_row));
                        }
                        // Re-apply any newer local unsaved edits on top of the fetched chunk!
                        sheet.reapply_unsaved_edits_to_sheet(sheet_id);
                        sheet.recompute_comment_views(me.as_ref());
                        should_continue_loading = true;
                    }
                }
                if should_continue_loading {
                    self.maybe_load_active_sheet_chunk();
                }
            }
            BgEvent::SheetChunkFailed {
                spreadsheet_id,
                error,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.workbook.spreadsheet_id == spreadsheet_id {
                        sheet.chunk_in_flight = false;
                    }
                }
                self.toast_error(error);
            }
            BgEvent::CommentMutated { file_id, message } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_success(message);
                self.spawn_fetch_file_comments(file_id);
            }
            BgEvent::DocSaved {
                file_id,
                batch_id,
                doc,
                raw_bytes,
                rebased,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let _ = self.cache.write_doc_json(&file_id, &raw_bytes);
                let parsed = ParsedDocument::from_google_doc(&doc);
                let me = self.current_user().cloned();
                let mut next_batch_to_send: Option<(String, Option<String>, DocFlushBatch)> = None;
                if let ActiveView::Doc(page) = &mut self.active_view {
                    if page.file.id == file_id {
                        let done_batch = if batch_id > 0 {
                            page.flush_state.complete_in_flight_ok()
                        } else {
                            None
                        };
                        let has_more_queued = !page.flush_state.queued.is_empty();
                        page.doc = parsed;
                        let active_tab = page.doc.tabs.get(page.active_tab).cloned();
                        // Item 18 + Wave 6 #2: rebuild queued Batch 2+ (paragraphs AND table_ops)
                        // against the fresh post-Batch-1 tab coordinates BEFORE dispatching!
                        if let Some(ref fresh_tab) = active_tab {
                            if let Some(next_q) = page.flush_state.queued.first_mut() {
                                let (fresh_base, reanchored_target) = reanchor_paragraphs_to_tab(
                                    &next_q.base_paragraphs,
                                    &next_q.target_paragraphs,
                                    fresh_tab,
                                );
                                let reanchored_table_ops = reanchor_table_ops_to_tab(
                                    &next_q.base_paragraphs,
                                    &fresh_base,
                                    &next_q.table_ops,
                                    fresh_tab,
                                );
                                let rebuilt_reqs = build_surgical_batch_requests(
                                    &fresh_base,
                                    &reanchored_target,
                                    &reanchored_table_ops,
                                    Some(&fresh_tab.tab_id),
                                );
                                next_q.base_paragraphs = fresh_base;
                                next_q.target_paragraphs = reanchored_target;
                                next_q.table_ops = reanchored_table_ops;
                                next_q.requests = rebuilt_reqs;
                            }
                        }
                        let tail_target = page
                            .flush_state
                            .queued
                            .last()
                            .map(|b| b.target_paragraphs.clone());
                        if let Some(ed) = &mut page.editor {
                            if let Some(done) = &done_batch {
                                // NEVER overwrite live keystrokes typed while batch was in flight!
                                ed.on_batch_saved(
                                    &done.target_paragraphs,
                                    active_tab.as_ref(),
                                    has_more_queued,
                                );
                                // Keep `ed.base_paragraphs` synced to the tail of `queued` when
                                // more batches are pending so live typing forms a clean delta!
                                if has_more_queued {
                                    if let Some(tail) = tail_target {
                                        ed.base_paragraphs = tail;
                                    }
                                }
                            }
                        }
                        let mut dummy = HyperlinkRegistry::new();
                        page.invalidate_render_cache();
                        page.re_render(page.last_render_width, me.as_ref(), &mut dummy);

                        // Automatically dispatch the next queued batch (if any)!
                        if let Some(next_b) = page.flush_state.take_next_dispatch() {
                            next_batch_to_send =
                                Some((page.file.id.clone(), page.doc.revision_id.clone(), next_b));
                        }
                    }
                }
                if let Some((fid, rev, batch)) = next_batch_to_send {
                    self.dispatch_doc_flush_batch(fid, rev, batch);
                } else if rebased {
                    self.toast_success("Auto-rebased over remote edit & saved");
                } else {
                    self.toast_success("Saved to Google Docs");
                }
            }
            BgEvent::DocSavedFast {
                file_id,
                batch_id,
                tab_idx,
                new_revision_id,
                committed_paragraphs,
                rebased,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let mut next_batch_to_send: Option<(String, Option<String>, DocFlushBatch)> = None;
                if let ActiveView::Doc(page) = &mut self.active_view {
                    if page.file.id == file_id {
                        if batch_id > 0 {
                            let _ = page.flush_state.complete_in_flight_ok();
                        }
                        let has_more_queued = !page.flush_state.queued.is_empty();
                        page.doc.revision_id = Some(new_revision_id);
                        let normalized = if let Some(base_tab) = page.doc.tabs.get(tab_idx).cloned()
                        {
                            let (updated_tab, norm) =
                                DocEditorState::apply_committed_paragraphs_to_tab(
                                    &base_tab,
                                    &committed_paragraphs,
                                );
                            page.doc.tabs[tab_idx] = updated_tab.clone();
                            // Rebuild next queued batch (paragraphs AND table_ops) against updated tab!
                            if let Some(next_q) = page.flush_state.queued.first_mut() {
                                let (fresh_base, reanchored_target) = reanchor_paragraphs_to_tab(
                                    &next_q.base_paragraphs,
                                    &next_q.target_paragraphs,
                                    &updated_tab,
                                );
                                let reanchored_table_ops = reanchor_table_ops_to_tab(
                                    &next_q.base_paragraphs,
                                    &fresh_base,
                                    &next_q.table_ops,
                                    &updated_tab,
                                );
                                next_q.requests = build_surgical_batch_requests(
                                    &fresh_base,
                                    &reanchored_target,
                                    &reanchored_table_ops,
                                    Some(&updated_tab.tab_id),
                                );
                                next_q.base_paragraphs = fresh_base;
                                next_q.target_paragraphs = reanchored_target;
                                next_q.table_ops = reanchored_table_ops;
                            }
                            norm
                        } else {
                            committed_paragraphs
                        };
                        let tail_target = page
                            .flush_state
                            .queued
                            .last()
                            .map(|b| b.target_paragraphs.clone());
                        if let Some(ed) = &mut page.editor {
                            ed.on_batch_saved_fast(&normalized, has_more_queued);
                            if has_more_queued {
                                if let Some(tail) = tail_target {
                                    ed.base_paragraphs = tail;
                                }
                            }
                        }
                        page.invalidate_render_cache();

                        // Automatically dispatch the next queued batch (if any)!
                        if let Some(next_b) = page.flush_state.take_next_dispatch() {
                            next_batch_to_send =
                                Some((page.file.id.clone(), page.doc.revision_id.clone(), next_b));
                        }
                    }
                }
                if let Some((fid, rev, batch)) = next_batch_to_send {
                    self.dispatch_doc_flush_batch(fid, rev, batch);
                } else if rebased {
                    self.toast_success("Auto-rebased over remote edit & saved");
                } else {
                    self.toast_success("Saved to Google Docs");
                }
            }
            BgEvent::DocBatchFailed {
                file_id,
                batch_id,
                error,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Doc(page) = &mut self.active_view {
                    if page.file.id == file_id
                        && page
                            .flush_state
                            .in_flight
                            .as_ref()
                            .is_none_or(|b| b.id == batch_id)
                    {
                        page.flush_state.complete_in_flight_err(error.clone());
                    }
                }
                self.toast_error(format!("Save failed: {error}"));
            }
            BgEvent::DocConflict {
                file_id,
                batch_id,
                snippets,
                remote_doc,
                raw_bytes,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Doc(page) = &mut self.active_view {
                    if page.file.id == file_id
                        && page
                            .flush_state
                            .in_flight
                            .as_ref()
                            .is_none_or(|b| b.id == batch_id)
                    {
                        page.flush_state
                            .complete_in_flight_err("Revision conflict with remote edits".into());
                    }
                }
                self.pending_conflict_doc = Some((*remote_doc, raw_bytes));
                self.conflict_modal.open_with(snippets);
            }
            BgEvent::SheetSaved {
                file_id,
                reload_needed,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let mut flush_more = false;
                let reload_file = if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.file.id == file_id {
                        sheet.saving = false;
                        if !sheet.pending_batch.is_empty() {
                            flush_more = true;
                        }
                        if reload_needed {
                            Some((
                                sheet.file.clone(),
                                sheet.workbook.active().map(|g| g.sheet_id),
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if flush_more {
                    self.spawn_flush_active_sheet();
                } else {
                    self.toast_success("Saved to Google Sheets");
                }
                if let Some((f, gid)) = reload_file {
                    self.spawn_fetch_sheet(f, gid);
                }
            }
            BgEvent::SheetBatchFailed {
                file_id,
                batch,
                error,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.file.id == file_id {
                        sheet.saving = false;
                        if let Some((mut prev, _)) = sheet.failed_batch.take() {
                            prev.merge_from(*batch);
                            sheet.failed_batch = Some((prev, error.clone()));
                        } else {
                            sheet.failed_batch = Some((*batch, error.clone()));
                        }
                    }
                }
                self.toast_error(format!(
                    "Sheet save failed (C-↵ retry · C-q discard): {error}"
                ));
            }
            BgEvent::ImageLoaded {
                object_id,
                png_bytes,
                width_px,
                height_px,
            } => {
                let kitty_id = self.next_kitty_image_id;
                self.next_kitty_image_id = self.next_kitty_image_id.wrapping_add(1).max(1);
                self.loaded_images.insert(
                    object_id.clone(),
                    LoadedDocImage {
                        object_id,
                        kitty_id,
                        png_bytes,
                        width_px,
                        height_px,
                        transmitted: false,
                        virtual_placement: None,
                    },
                );
            }
            BgEvent::PermissionsLoaded {
                file_id,
                permissions,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if self
                    .sharing_modal
                    .file
                    .as_ref()
                    .is_some_and(|f| f.id == file_id)
                {
                    self.sharing_modal.set_permissions(permissions);
                }
            }
            BgEvent::PermissionMutated { file_id, message } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_success(message);
                self.spawn_fetch_permissions(file_id);
            }
            BgEvent::ChangesDetected {
                new_token,
                changed_ids,
            } => {
                self.cache.data.changes_page_token = Some(new_token);
                if !changed_ids.is_empty() && !self.single_file_mode {
                    for id in &changed_ids {
                        self.hydrated_comment_ids.remove(id);
                    }
                    self.refresh_active_list();
                }
            }
            BgEvent::ApiError(err) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.chunk_in_flight = false;
                    sheet.saving = false;
                }
                let lower = err.to_ascii_lowercase();
                if lower.contains("403")
                    || lower.contains("401")
                    || lower.contains("service_disabled")
                    || lower.contains("insufficient")
                    || lower.contains("console.cloud.google.com")
                    || lower.contains("failed to load doc")
                    || lower.contains("failed to load sheet")
                {
                    let title =
                        if lower.contains("sheets api") && lower.contains("service_disabled") {
                            "Google Sheets API Disabled (403)"
                        } else if lower.contains("docs api") && lower.contains("service_disabled") {
                            "Google Docs API Disabled (403)"
                        } else {
                            "Google Workspace API Error"
                        };
                    let can_retry = self.last_open_attempt.is_some();
                    self.api_error_modal.open_for(title, err.clone(), can_retry);
                }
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
                match Self::try_build_clients(&self.config, &self.paths) {
                    Ok(clients) => {
                        self.clients = Some(clients);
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
            BgEvent::AgyPanesLoaded(panes) => {
                if self.agy_modal.open {
                    self.agy_modal.set_live_panes(panes);
                }
            }
            BgEvent::AgyModelsLoaded(models) => {
                self.agy_modal.set_models(models.clone());
                self.ai_composer.set_models(models);
            }
            BgEvent::AiStreamUpdate {
                doc_id,
                thread_id,
                event,
            } => {
                self.handle_ai_stream_event(&doc_id, &thread_id, event);
            }
        }
    }

    fn handle_paste(&mut self, pasted: &str) {
        if self.login_modal.open {
            let action = self.login_modal.handle_paste(pasted);
            self.apply_login_action(action);
        } else if self.agy_modal.open {
            self.agy_modal.handle_paste(pasted);
        } else if self.ai_composer.open {
            self.ai_composer.input.insert_str(pasted);
        } else if self.sharing_modal.open && self.sharing_modal.focus == ShareFocus::AddInput {
            self.sharing_modal.email_input.insert_str(pasted.trim());
        } else if self.cell_note_modal.open && !self.cell_note_modal.read_only {
            self.cell_note_modal.input.insert_str(pasted);
        } else if self.sheet_goto_active {
            self.sheet_goto_input.insert_str(pasted.trim());
        } else if self.comment_modal.open {
            self.comment_modal.input.insert_str(pasted);
        } else if self.text_prompt.open {
            self.text_prompt.input.insert_str(pasted.trim());
        } else if self.search_active {
            self.search_input.insert_str(pasted.trim());
            self.rebuild_dashboard_rows();
        } else if self.page_search_active {
            self.page_search_input.insert_str(pasted.trim());
            let q = self.page_search_input.text().trim().to_string();
            if let ActiveView::Sheet(sheet) = &mut self.active_view {
                if sheet.pane_mode == SheetPaneMode::CommentsSplit {
                    sheet.comments_sidebar.search_query = if q.is_empty() { None } else { Some(q) };
                } else {
                    sheet.run_search(&q);
                }
            }
        } else if self.create_modal.open {
            match self.create_modal.focus {
                CreateFieldFocus::Title => self.create_modal.title_input.insert_str(pasted.trim()),
                CreateFieldFocus::MarkdownContent => {
                    self.create_modal.content_input.insert_str(pasted)
                }
            }
        } else if self.hyperlink_modal.open {
            match self.hyperlink_modal.focus {
                crate::ui::modals::HyperlinkFieldFocus::Text => {
                    self.hyperlink_modal.text_input.insert_str(pasted.trim());
                }
                crate::ui::modals::HyperlinkFieldFocus::Url => {
                    self.hyperlink_modal.url_input.insert_str(pasted.trim());
                }
            }
        } else if let ActiveView::Doc(doc) = &mut self.active_view {
            if let Some(ed) = &mut doc.editor {
                let _ = ed.handle_paste(pasted);
            }
        } else if let ActiveView::Sheet(sheet) = &mut self.active_view {
            if sheet.cell_editor.open {
                sheet.cell_editor.input.insert_str(pasted);
            } else if sheet.editing && !self.offline {
                let n = sheet.paste_tsv_at_cursor(pasted);
                if n > 0 {
                    self.toast_success(format!("Pasted {n} cell(s) from clipboard"));
                }
            }
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.has_blocking_modal() {
            return;
        }
        match &mut self.active_view {
            ActiveView::Dashboard => match mouse.kind {
                MouseEventKind::ScrollDown => self.move_cursor(1),
                MouseEventKind::ScrollUp => self.move_cursor(-1),
                _ => {}
            },
            ActiveView::Doc(doc) => match mouse.kind {
                MouseEventKind::ScrollDown => {
                    doc.cursor_line =
                        (doc.cursor_line + 3).min(doc.rendered.lines.len().saturating_sub(1));
                    doc.sync_comment_to_cursor();
                }
                MouseEventKind::ScrollUp => {
                    doc.cursor_line = doc.cursor_line.saturating_sub(3);
                    doc.sync_comment_to_cursor();
                }
                _ => {}
            },
            ActiveView::Sheet(sheet) => match mouse.kind {
                MouseEventKind::ScrollDown => {
                    sheet.move_cursor(3, 0);
                    self.maybe_load_active_sheet_chunk();
                }
                MouseEventKind::ScrollUp => sheet.move_cursor(-3, 0),
                _ => {}
            },
        }
    }

    fn has_blocking_modal(&self) -> bool {
        self.login_modal.open
            || self.create_modal.open
            || self.snooze_modal.open
            || self.comment_modal.open
            || self.ai_composer.open
            || self.agy_modal.open
            || self.comment_filter_modal.open
            || self.post_picker_modal.open
            || self.confirm_modal.open
            || self.text_prompt.open
            || self.hyperlink_modal.open
            || self.table_menu_modal.open
            || self.insert_table_modal.open
            || self.sheet_tabs_modal.open
            || self.dropdown_picker_modal.open
            || self.sheet_format_modal.open
            || self.sheet_table_modal.open
            || self.cell_note_modal.open
            || self.conflict_modal.open
            || self.api_error_modal.open
            || self.discard_modal.open
            || self.sharing_modal.open
            || self.image_zoom_modal.open
            || self.link_picker.open
            || self.help_modal.open
            || self.exit_modal.open
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<AppExit> {
        // P0: Never hijack Ctrl+C as Quit when the Sheet cell editor, note modal, hyperlink modal,
        // or Go-To prompt is open — route Ctrl+C there so it cleanly cancels the edit!
        let ctrl_c_owned_by_editor = matches!(
            &self.active_view,
            ActiveView::Sheet(s) if s.cell_editor.open
        ) || self.cell_note_modal.open
            || self.hyperlink_modal.open
            || self.ai_composer.open
            || self.agy_modal.open
            || self.sheet_goto_active;
        if key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !self.login_modal.open
            && !ctrl_c_owned_by_editor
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

        if self.discard_modal.open {
            match self.discard_modal.handle_key(key) {
                DiscardAction::Discard => {
                    if let Some(target) = self.discard_target.take() {
                        match target {
                            DiscardTarget::CreateModal => self.create_modal.close(),
                            DiscardTarget::SharingModal => self.sharing_modal.close(),
                            DiscardTarget::CommentModal => self.comment_modal.close(),
                            DiscardTarget::AiComposerModal => self.ai_composer.close(),
                            DiscardTarget::TextPrompt => self.text_prompt.close(),
                            DiscardTarget::HyperlinkModal => {
                                self.hyperlink_target_is_sheet = false;
                                self.hyperlink_modal.close();
                            }
                            DiscardTarget::CellNoteModal => self.cell_note_modal.close(),
                        }
                    }
                }
                DiscardAction::Cancel => {
                    self.discard_target = None;
                }
                DiscardAction::None => {}
            }
            return None;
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

        if self.api_error_modal.open {
            match self.api_error_modal.handle_key(key) {
                ApiErrorModalAction::OpenUrl(url) => self.open_in_browser(&url),
                ApiErrorModalAction::CopyUrl(url) => {
                    let _ = copy_to_clipboard(&url);
                    self.toast_success("Copied to clipboard (OSC 52)");
                }
                ApiErrorModalAction::OpenLogin => self.open_login_wizard(),
                ApiErrorModalAction::Retry => {
                    if let Some((file, gid)) = self.last_open_attempt.clone() {
                        self.open_file(file, gid);
                    }
                }
                ApiErrorModalAction::Close | ApiErrorModalAction::None => {}
            }
            return None;
        }

        if self.image_zoom_modal.open {
            self.image_zoom_modal.handle_key(key);
            return None;
        }

        if self.confirm_modal.open {
            if let ConfirmModalOutcome::Confirm(action) = self.confirm_modal.handle_key(key) {
                self.execute_confirm_action(*action);
            }
            return None;
        }

        if self.post_picker_modal.open {
            if let CommentPostPickerAction::Pick(post) = self.post_picker_modal.handle_key(key) {
                if let Some(rid) = post.reply_id {
                    self.comment_modal
                        .open_edit_reply(post.comment_id, rid, &post.full_content);
                } else {
                    self.comment_modal
                        .open_edit(post.comment_id, &post.full_content);
                }
            }
            return None;
        }

        if self.comment_filter_modal.open {
            let me = self.current_user().cloned();
            let cur_cfg = match &self.active_view {
                ActiveView::Doc(d) => d.comment_cfg,
                ActiveView::Sheet(s) => s.comment_cfg,
                _ => Default::default(),
            };
            if let CommentFilterModalAction::Updated(new_cfg) =
                self.comment_filter_modal.handle_key(key, cur_cfg)
            {
                match &mut self.active_view {
                    ActiveView::Doc(doc) => {
                        doc.apply_comment_filter_config(new_cfg, me.as_ref());
                    }
                    ActiveView::Sheet(sheet) => {
                        sheet.apply_comment_filter_config(new_cfg, me.as_ref());
                    }
                    _ => {}
                }
            }
            return None;
        }

        if self.sharing_modal.open {
            let action = self.sharing_modal.handle_key(key);
            if action == SharingAction::RequestDiscard {
                self.discard_target = Some(DiscardTarget::SharingModal);
                self.discard_modal
                    .open_with_message("Discard unsent collaborator invite(s)?");
            } else {
                self.apply_sharing_action(action);
            }
            return None;
        }

        if self.link_picker.open {
            match self.link_picker.handle_key(key) {
                LinkPickerAction::Open(url) => self.follow_link_or_cross_open(&url),
                LinkPickerAction::OpenInBrowser(url) => self.open_in_browser(&url),
                LinkPickerAction::OpenNewTab(url) => self.follow_link_in_new_tab(&url),
                LinkPickerAction::Copy(_) => {
                    self.toast_success("Copied URL to clipboard (OSC 52)");
                }
                LinkPickerAction::Close | LinkPickerAction::None => {}
            }
            return None;
        }

        if self.hyperlink_modal.open {
            match self.hyperlink_modal.handle_key(key) {
                HyperlinkModalAction::Submit {
                    start_p,
                    start_c,
                    end_p,
                    end_c,
                    text,
                    url,
                } => {
                    let removed = url.trim().is_empty();
                    if self.hyperlink_target_is_sheet {
                        if let ActiveView::Sheet(sheet) = &mut self.active_view {
                            sheet.apply_cell_hyperlink(start_p, start_c, &text, &url);
                        }
                    } else if let ActiveView::Doc(doc) = &mut self.active_view {
                        if let Some(ed) = &mut doc.editor {
                            ed.apply_hyperlink_result(start_p, start_c, end_p, end_c, &text, &url);
                        }
                    }
                    self.hyperlink_target_is_sheet = false;
                    self.toast_success(if removed {
                        "Removed hyperlink"
                    } else {
                        "Updated hyperlink"
                    });
                }
                HyperlinkModalAction::RequestDiscard => {
                    self.discard_target = Some(DiscardTarget::HyperlinkModal);
                    self.discard_modal
                        .open_with_message("Discard hyperlink changes?");
                }
                HyperlinkModalAction::Cancel => {
                    self.hyperlink_target_is_sheet = false;
                }
                HyperlinkModalAction::None => {}
            }
            return None;
        }

        if self.sheet_tabs_modal.open {
            let me = self.current_user().cloned();
            match self.sheet_tabs_modal.handle_key(key) {
                SheetTabsModalAction::Switch(idx) => {
                    if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                    {
                        self.spawn_flush_active_sheet();
                    }
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.switch_sheet(idx, me.as_ref());
                    }
                    self.maybe_load_active_sheet_chunk();
                }
                SheetTabsModalAction::AddTab => {
                    if self.offline {
                        self.toast_warning("Offline mode — cannot add tabs");
                    } else {
                        self.text_prompt.open_for(
                            "Add New Worksheet Tab",
                            "Sheet title...",
                            "",
                            PromptPurpose::SheetAddTab,
                        );
                    }
                }
                SheetTabsModalAction::RenameTab {
                    sheet_id,
                    current_title,
                } => {
                    if self.offline {
                        self.toast_warning("Offline mode — cannot rename tabs");
                    } else {
                        self.text_prompt.open_for(
                            "Rename Worksheet Tab",
                            "New tab title...",
                            &current_title,
                            PromptPurpose::SheetRenameTab { sheet_id },
                        );
                    }
                }
                SheetTabsModalAction::RequestDeleteTab { sheet_id, title } => {
                    if self.offline {
                        self.toast_warning("Offline mode — cannot delete tabs");
                    } else {
                        let too_few = matches!(
                            &self.active_view,
                            ActiveView::Sheet(s) if s.workbook.sheets.len() <= 1
                        );
                        if too_few {
                            self.toast_warning("Cannot delete the only worksheet tab");
                        } else {
                            self.confirm_modal.open_for(
                                "Delete Worksheet Tab",
                                format!(
                                    "Permanently delete tab \"{title}\"? This cannot be undone."
                                ),
                                true,
                                PendingConfirmAction::DeleteSheetTab { sheet_id, title },
                            );
                        }
                    }
                }
                SheetTabsModalAction::Close | SheetTabsModalAction::None => {}
            }
            return None;
        }

        if self.dropdown_picker_modal.open {
            if let DropdownPickerAction::Select { row, col, value } =
                self.dropdown_picker_modal.handle_key(key)
            {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.apply_cell_edits(vec![(row, col, value.clone())]);
                }
                self.toast_success(format!("Selected \"{value}\""));
            }
            return None;
        }

        if self.sheet_format_modal.open {
            let act = self.sheet_format_modal.handle_key(key);
            if !matches!(act, SheetFormatAction::None | SheetFormatAction::Close) {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.apply_selection_format(act);
                }
                self.toast_info("Updated cell formatting (auto-saving)");
            }
            return None;
        }

        if self.sheet_table_modal.open {
            let act = self.sheet_table_modal.handle_key(key);
            if !matches!(
                act,
                SheetTableMenuAction::None | SheetTableMenuAction::Close
            ) {
                self.apply_sheet_table_action(act);
            }
            return None;
        }

        if self.cell_note_modal.open {
            match self.cell_note_modal.handle_key(key) {
                CellNoteModalAction::Save { row, col, note } => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.apply_cell_note(row, col, note);
                    }
                    self.toast_info("Updated cell note (auto-saving)");
                }
                CellNoteModalAction::RequestDiscard => {
                    self.discard_target = Some(DiscardTarget::CellNoteModal);
                    self.discard_modal
                        .open_with_message("Discard changes to cell note?");
                }
                CellNoteModalAction::Cancel | CellNoteModalAction::None => {}
            }
            return None;
        }

        if self.table_menu_modal.open {
            let act = self.table_menu_modal.handle_key(key);
            if !matches!(act, TableMenuAction::None | TableMenuAction::Close) {
                self.apply_table_menu_action(act);
            }
            return None;
        }

        if self.insert_table_modal.open {
            if let InsertTableModalAction::Insert { rows, cols } =
                self.insert_table_modal.handle_key(key)
            {
                self.apply_insert_table(rows, cols);
            }
            return None;
        }

        if self.conflict_modal.open {
            match self.conflict_modal.handle_key(key) {
                ConflictAction::ReloadRemote => {
                    if let Some((remote_doc, raw_bytes)) = self.pending_conflict_doc.take() {
                        let me = self.current_user().cloned();
                        if let ActiveView::Doc(page) = &mut self.active_view {
                            let _ = self.cache.write_doc_json(&page.file.id, &raw_bytes);
                            page.doc = ParsedDocument::from_google_doc(&remote_doc);
                            page.flush_state.discard_failed();
                            if let Some(tab) = page.doc.tabs.get(page.active_tab).cloned() {
                                if let Some(ed) = &mut page.editor {
                                    ed.revert_to_tab(&tab);
                                }
                            }
                            let mut dummy = HyperlinkRegistry::new();
                            page.re_render(page.last_render_width, me.as_ref(), &mut dummy);
                        }
                        self.toast_info("Reloaded latest remote revision");
                    }
                }
                ConflictAction::ForceSave => {
                    if let Some((remote_doc, _)) = self.pending_conflict_doc.take() {
                        let remote_parsed = ParsedDocument::from_google_doc(&remote_doc);
                        if let ActiveView::Doc(page) = &mut self.active_view {
                            page.doc.revision_id = remote_parsed.revision_id.clone();
                            // Item 18 + Wave 6 #2: re-anchor the parked failed batch (paragraphs
                            // AND table_ops) onto `remote_doc`'s fresh coordinates BEFORE ForceSave!
                            if let Some((ref mut failed, _)) = page.flush_state.failed_batch {
                                if let Some(rtab) = remote_parsed.tabs.get(failed.tab_idx) {
                                    let (fresh_base, reanchored_target) =
                                        reanchor_paragraphs_to_tab(
                                            &failed.base_paragraphs,
                                            &failed.target_paragraphs,
                                            rtab,
                                        );
                                    let reanchored_table_ops = reanchor_table_ops_to_tab(
                                        &failed.base_paragraphs,
                                        &fresh_base,
                                        &failed.table_ops,
                                        rtab,
                                    );
                                    failed.requests = build_surgical_batch_requests(
                                        &fresh_base,
                                        &reanchored_target,
                                        &reanchored_table_ops,
                                        Some(&rtab.tab_id),
                                    );
                                    failed.base_paragraphs = fresh_base;
                                    failed.target_paragraphs = reanchored_target;
                                    failed.table_ops = reanchored_table_ops;
                                }
                            }
                        }
                        self.retry_failed_doc_flush(true);
                    }
                }
                ConflictAction::Cancel | ConflictAction::None => {}
            }
            return None;
        }

        if self.text_prompt.open {
            match self.text_prompt.handle_key(key) {
                TextPromptAction::Submit { purpose, value } => {
                    self.handle_text_prompt_submit(purpose, value);
                }
                TextPromptAction::RequestDiscard => {
                    self.discard_target = Some(DiscardTarget::TextPrompt);
                    self.discard_modal
                        .open_with_message("Discard entered text?");
                }
                TextPromptAction::Cancel | TextPromptAction::None => {}
            }
            return None;
        }

        if self.agy_modal.open {
            match self.agy_modal.handle_key(key) {
                AgyModalAction::Launch(req) => {
                    let (ok, msg) = execute_agy_launch(&req);
                    if ok {
                        self.toast_success(format!("✦ {msg}"));
                    } else {
                        self.toast_error(msg);
                    }
                }
                AgyModalAction::EditPromptInExternalEditor => {
                    self.pending_agy_editor = true;
                }
                AgyModalAction::Close | AgyModalAction::None => {}
            }
            return None;
        }

        if self.ai_composer.open {
            match self.ai_composer.handle_key(key) {
                AiComposerAction::Submit {
                    kind,
                    question,
                    model,
                } => {
                    self.submit_ai_question(kind, question, model);
                }
                AiComposerAction::RequestDiscard => {
                    self.discard_target = Some(DiscardTarget::AiComposerModal);
                    self.discard_modal
                        .open_with_message("Discard draft AI question?");
                }
                AiComposerAction::Cancel | AiComposerAction::None => {}
            }
            return None;
        }

        if self.comment_modal.open {
            match self.comment_modal.handle_key(key) {
                CommentModalAction::Submit { kind, content } => {
                    self.submit_comment_mutation(kind, content);
                }
                CommentModalAction::RequestDiscard => {
                    self.discard_target = Some(DiscardTarget::CommentModal);
                    self.discard_modal
                        .open_with_message("Discard draft comment?");
                }
                CommentModalAction::Cancel | CommentModalAction::None => {}
            }
            return None;
        }

        if self.create_modal.open {
            match self.create_modal.handle_key(key) {
                CreateModalAction::Create {
                    title,
                    kind,
                    initial_markdown,
                } => {
                    self.spawn_create_file(title, kind, initial_markdown);
                }
                CreateModalAction::RequestDiscard => {
                    self.discard_target = Some(DiscardTarget::CreateModal);
                    self.discard_modal
                        .open_with_message("Discard new document draft?");
                }
                CreateModalAction::Cancel | CreateModalAction::None => {}
            }
            return None;
        }

        if self.snooze_modal.open {
            match self.snooze_modal.handle_key(key) {
                SnoozeModalAction::Snooze {
                    preset,
                    wake_on_updates,
                } => {
                    let targets = std::mem::take(&mut self.snooze_target_ids);
                    let now = Utc::now();
                    let wake = preset.wake_time(now);
                    let count = targets.len();
                    for id in &targets {
                        let mod_time = self.cache.get_file(id).and_then(|f| f.modified_time);
                        self.state
                            .snooze(id.clone(), wake, wake_on_updates, mod_time);
                        self.marked_ids.remove(id);
                    }
                    let _ = self.state.save(&self.paths.state_file);
                    self.rebuild_dashboard_rows();
                    if count == 1 {
                        let name = self
                            .cache
                            .get_file(&targets[0])
                            .map(|f| f.name.as_str())
                            .unwrap_or("file");
                        self.toast_success(format!("Snoozed \"{name}\" ({})", preset.label()));
                    } else if count > 1 {
                        self.toast_success(format!("Snoozed {count} files ({})", preset.label()));
                    }
                }
                SnoozeModalAction::Unsnooze => {
                    let targets = std::mem::take(&mut self.snooze_target_ids);
                    let count = targets.len();
                    for id in &targets {
                        self.state.unsnooze(id);
                        self.marked_ids.remove(id);
                    }
                    let _ = self.state.save(&self.paths.state_file);
                    self.rebuild_dashboard_rows();
                    self.toast_success(format!("Unsnoozed {count} file(s)"));
                }
                SnoozeModalAction::Cancel => {
                    self.snooze_target_ids.clear();
                }
                SnoozeModalAction::None => {}
            }
            return None;
        }

        let in_text_editor = matches!(
            &self.active_view,
            ActiveView::Doc(d) if d.editor.as_ref().is_some_and(|e| e.is_insert_mode())
        ) || matches!(
            &self.active_view,
            ActiveView::Sheet(s) if s.cell_editor.open
        );
        if !self.search_active
            && !self.page_search_active
            && !self.sheet_goto_active
            && !in_text_editor
            && key.code == KeyCode::Char('?')
        {
            self.help_modal.toggle();
            return None;
        }

        match &self.active_view {
            ActiveView::Dashboard => self.handle_dashboard_key(key),
            ActiveView::Doc(_) => {
                self.handle_doc_key(key);
                None
            }
            ActiveView::Sheet(_) => {
                self.handle_sheet_key(key);
                None
            }
        }
    }

    fn follow_link_or_cross_open(&mut self, url: &str) {
        if let Some(target) = parse_workspace_target(url) {
            if matches!(target.hint, TargetHint::Doc | TargetHint::Sheet) {
                if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                {
                    self.spawn_flush_active_sheet();
                }
                self.toast_info(format!(
                    "Cross-opening Workspace file `{}`...",
                    target.file_id
                ));
                self.open_launch_target(target);
                return;
            }
        }
        let cross = classify_cross_dash_url(url);
        if matches!(
            cross,
            CrossDashTarget::CalDash { .. } | CrossDashTarget::DriveDash { .. }
        ) {
            if let Some((bin_name, _tab_title, args)) =
                build_target_args(&cross, self.paths.account.as_deref())
            {
                if let Some(bin_path) = resolve_sibling_binary(bin_name) {
                    self.pending_cross_dash =
                        Some((bin_name.to_string(), bin_path, args, url.to_string()));
                    return;
                }
            }
        }
        self.open_in_browser(url);
    }

    fn follow_link_in_new_tab(&mut self, url: &str) {
        if let Some(target) = parse_workspace_target(url) {
            if matches!(target.hint, TargetHint::Doc | TargetHint::Sheet) {
                let kind = match target.hint {
                    TargetHint::Sheet => FileKind::Sheet,
                    _ => FileKind::Doc,
                };
                let synth = self
                    .cache
                    .get_file(&target.file_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        synthetic_drive_file(&target.file_id, &target.file_id, kind)
                    });
                self.open_file_in_new_tab(synth);
                return;
            }
        }
        let cross = classify_cross_dash_url(url);
        if matches!(
            cross,
            CrossDashTarget::CalDash { .. } | CrossDashTarget::DriveDash { .. }
        ) {
            if let Some((bin_name, tab_title, args)) =
                build_target_args(&cross, self.paths.account.as_deref())
            {
                if let Some(bin_path) = resolve_sibling_binary(bin_name) {
                    if spawn_in_kmux_tab(tab_title, &bin_path, &args) {
                        self.toast_success(format!("Opened in new kmux tab ({bin_name})"));
                        return;
                    }
                    self.pending_cross_dash =
                        Some((bin_name.to_string(), bin_path, args, url.to_string()));
                    return;
                }
            }
        }
        self.open_in_browser(url);
    }

    fn run_cross_dash_handoff(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        bin_name: &str,
        bin_path: &std::path::Path,
        args: &[String],
        fallback_url: &str,
    ) {
        {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(b"\x1b[0 q\x1b]112\x07");
            let _ = delete_kitty_images(&mut stdout);
            let _ = pop_kitty_keyboard_flags(&mut stdout);
            let _ = crossterm::execute!(
                stdout,
                DisableBracketedPaste,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            let _ = stdout.flush();
        }
        self.last_cursor_appearance = CursorAppearance::Default;

        let status_res = std::process::Command::new(bin_path)
            .args(args)
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .status();

        {
            let mut stdout = io::stdout();
            let _ = enable_raw_mode();
            let _ = crossterm::execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste,
                EnableFocusChange
            );
            let _ = push_kitty_keyboard_flags(&mut stdout);
            let _ = set_window_title(&mut stdout, "gdocs-dash");
            let _ = set_pin_icon(&mut stdout, PIN_ICON_GDOCS);
            let _ = stdout.flush();
        }
        for img in self.loaded_images.values_mut() {
            img.transmitted = false;
            img.virtual_placement = None;
        }
        let _ = terminal.clear();

        match status_res {
            Ok(st) if st.success() => {
                self.toast_info(format!("Returned from {bin_name}"));
            }
            Ok(st) => {
                self.toast_warning(format!("{bin_name} exited with status {st}"));
            }
            Err(_) => {
                self.open_in_browser(fallback_url);
            }
        }
    }

    fn submit_comment_mutation(&mut self, kind: CommentModalKind, content: String) {
        if self.offline {
            self.toast_warning("Cannot post comments in offline mode");
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let file_id = match &self.active_view {
            ActiveView::Doc(d) => d.file.id.clone(),
            ActiveView::Sheet(s) => s.file.id.clone(),
            ActiveView::Dashboard => return,
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            let res = match kind {
                CommentModalKind::NewComment { quoted } => clients
                    .drive
                    .create_comment(&file_id, &content, quoted.as_deref())
                    .await
                    .map(|_| "Posted comment".to_string()),
                CommentModalKind::Reply { comment_id, .. } => clients
                    .drive
                    .create_reply(&file_id, &comment_id, &content, None)
                    .await
                    .map(|_| "Posted reply".to_string()),
                CommentModalKind::EditComment { comment_id } => clients
                    .drive
                    .update_comment(&file_id, &comment_id, &content)
                    .await
                    .map(|_| "Updated comment".to_string()),
                CommentModalKind::EditReply {
                    comment_id,
                    reply_id,
                } => clients
                    .drive
                    .update_reply(&file_id, &comment_id, &reply_id, &content)
                    .await
                    .map(|_| "Updated reply".to_string()),
            };
            match res {
                Ok(message) => {
                    let _ = tx.send(BgEvent::CommentMutated { file_id, message });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Comment failed: {err:#}")));
                }
            }
        });
    }

    fn execute_confirm_action(&mut self, action: PendingConfirmAction) {
        match action {
            PendingConfirmAction::DiscardEditSession => {
                let me = self.current_user().cloned();
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.editor = None;
                    let mut dummy = HyperlinkRegistry::new();
                    doc.re_render(doc.last_render_width, me.as_ref(), &mut dummy);
                }
                self.toast_info("Discarded uncommitted edits — returned to Viewing");
                return;
            }
            PendingConfirmAction::DiscardFailedBatch => {
                let me = self.current_user().cloned();
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.flush_state.discard_failed();
                    if let Some(tab) = doc.doc.tabs.get(doc.active_tab).cloned() {
                        if let Some(ed) = &mut doc.editor {
                            ed.revert_to_tab(&tab);
                        }
                    }
                    let mut dummy = HyperlinkRegistry::new();
                    doc.re_render(doc.last_render_width, me.as_ref(), &mut dummy);
                }
                self.toast_warning("Discarded failed save batch");
                return;
            }
            PendingConfirmAction::DeleteSheetTab { sheet_id, title } => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.workbook.sheets.len() <= 1 {
                        self.toast_warning("Cannot delete the only worksheet tab");
                        return;
                    }
                    sheet.pending_batch.queue_delete_sheet(sheet_id);
                    sheet.last_edit_at = Some(Instant::now());
                }
                self.toast_info(format!("Deleting tab \"{title}\"..."));
                self.spawn_flush_active_sheet();
                return;
            }
            PendingConfirmAction::DiscardSheetEditSession => {
                let reload_file = if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.pending_batch = SheetPendingBatch::default();
                    sheet.failed_batch = None;
                    sheet.editing = false;
                    sheet.undo_stack.clear();
                    sheet.redo_stack.clear();
                    Some((
                        sheet.file.clone(),
                        sheet.workbook.active().map(|g| g.sheet_id),
                    ))
                } else {
                    None
                };
                self.toast_warning("Discarded uncommitted sheet edits — returned to Viewing");
                if let Some((f, gid)) = reload_file {
                    if !self.offline {
                        self.spawn_fetch_sheet(f, gid);
                    }
                }
                return;
            }
            PendingConfirmAction::DiscardSheetFailedBatch => {
                let reload_file = if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.failed_batch = None;
                    sheet.pending_batch = SheetPendingBatch::default();
                    Some((
                        sheet.file.clone(),
                        sheet.workbook.active().map(|g| g.sheet_id),
                    ))
                } else {
                    None
                };
                self.toast_warning("Discarded failed sheet save batch");
                if let Some((f, gid)) = reload_file {
                    if !self.offline {
                        self.spawn_fetch_sheet(f, gid);
                    }
                }
                return;
            }
            _ => {}
        }
        if self.offline {
            self.toast_warning("Offline mode — cannot modify comments");
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        match action {
            PendingConfirmAction::DiscardEditSession
            | PendingConfirmAction::DiscardFailedBatch
            | PendingConfirmAction::DeleteSheetTab { .. }
            | PendingConfirmAction::DiscardSheetEditSession
            | PendingConfirmAction::DiscardSheetFailedBatch => {}
            PendingConfirmAction::ResolveToggle { file_id, comment } => {
                self.toggle_resolve_selected_comment(file_id, comment);
            }
            PendingConfirmAction::DeleteComment {
                file_id,
                comment_id,
            } => {
                self.in_flight += 1;
                tokio::spawn(async move {
                    match clients.drive.delete_comment(&file_id, &comment_id).await {
                        Ok(()) => {
                            let _ = tx.send(BgEvent::CommentMutated {
                                file_id,
                                message: "Deleted comment".to_string(),
                            });
                        }
                        Err(err) => {
                            let _ = tx
                                .send(BgEvent::ApiError(format!("Delete comment failed: {err:#}")));
                        }
                    }
                });
            }
            PendingConfirmAction::DeleteReply {
                file_id,
                comment_id,
                reply_id,
            } => {
                self.in_flight += 1;
                tokio::spawn(async move {
                    match clients
                        .drive
                        .delete_reply(&file_id, &comment_id, &reply_id)
                        .await
                    {
                        Ok(()) => {
                            let _ = tx.send(BgEvent::CommentMutated {
                                file_id,
                                message: "Deleted reply".to_string(),
                            });
                        }
                        Err(err) => {
                            let _ =
                                tx.send(BgEvent::ApiError(format!("Delete reply failed: {err:#}")));
                        }
                    }
                });
            }
        }
    }

    fn toggle_resolve_selected_comment(&mut self, file_id: String, comment: DriveComment) {
        if self.offline {
            self.toast_warning("Cannot resolve comments in offline mode");
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let action = if comment.resolved {
            "reopen"
        } else {
            "resolve"
        };
        let label = if comment.resolved {
            "Reopened comment"
        } else {
            "Resolved comment"
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients
                .drive
                .create_reply(&file_id, &comment.id, "", Some(action))
                .await
            {
                Ok(_) => {
                    let _ = tx.send(BgEvent::CommentMutated {
                        file_id,
                        message: label.to_string(),
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Resolve failed: {err:#}")));
                }
            }
        });
    }

    fn handle_doc_key(&mut self, key: KeyEvent) {
        // Sticky error banner shortcuts work in BOTH Edit & Viewing modes!
        let has_failed_batch =
            matches!(&self.active_view, ActiveView::Doc(d) if d.flush_state.has_failed());
        if has_failed_batch {
            if is_submit_key(key) {
                self.retry_failed_doc_flush(false);
                return;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('x') {
                self.confirm_modal.open_for(
                    "Discard Failed Save Batch",
                    "Discard the failed save batch and revert unsaved edits?",
                    true,
                    PendingConfirmAction::DiscardFailedBatch,
                );
                return;
            }
        }

        // Item 20: Handle live incremental `/` search BEFORE routing to Edit Mode so `/` passthrough works!
        let in_comments_pre = matches!(
            &self.active_view,
            ActiveView::Doc(d) if d.pane_mode == DocPaneMode::CommentsSplit && d.editor.is_none()
        );
        if self.page_search_active {
            if key.code == KeyCode::Esc {
                self.page_search_active = false;
                self.page_search_input.clear();
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments_pre {
                        doc.comments_sidebar.search_query = None;
                    } else {
                        doc.search_query = None;
                        doc.search_spans.clear();
                    }
                }
                return;
            }
            if key.code == KeyCode::Enter {
                let q = self.page_search_input.text().trim().to_string();
                self.page_search_active = false;
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments_pre {
                        doc.comments_sidebar.search_query =
                            if q.is_empty() { None } else { Some(q.clone()) };
                        if !q.is_empty() {
                            if let Some(idx) = doc.displayed_comments.iter().position(|d| {
                                crate::ui::comments::comment_matches_query(&d.comment, &q)
                            }) {
                                doc.comment_cursor = idx;
                                doc.comments_sidebar.pending_scroll_to_selected = true;
                                doc.comments_sidebar.scroll_to_thread(idx);
                            }
                        }
                    } else {
                        let count = doc.run_search(&q, true, false);
                        if doc.editor.is_some() {
                            doc.sync_editor_cursor_from_rendered();
                        }
                        self.toast_info(format!("Found {count} matches"));
                    }
                }
                return;
            }
            match self.page_search_input.handle_key(key) {
                ViAction::Submit => {
                    let q = self.page_search_input.text().trim().to_string();
                    self.page_search_active = false;
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        if in_comments_pre {
                            doc.comments_sidebar.search_query =
                                if q.is_empty() { None } else { Some(q) };
                        } else {
                            let count = doc.run_search(&q, true, false);
                            if doc.editor.is_some() {
                                doc.sync_editor_cursor_from_rendered();
                            }
                            self.toast_info(format!("Found {count} matches"));
                        }
                    }
                }
                ViAction::Escape => {
                    self.page_search_active = false;
                    self.page_search_input.clear();
                }
                _ => {
                    let q = self.page_search_input.text().trim().to_string();
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        if in_comments_pre {
                            doc.comments_sidebar.search_query =
                                if q.is_empty() { None } else { Some(q) };
                        } else {
                            doc.run_search(&q, true, false);
                            if doc.editor.is_some() {
                                doc.sync_editor_cursor_from_rendered();
                            }
                        }
                    }
                }
            }
            return;
        }

        // Route keys directly to the In-TUI WYSIWYG Vim Editor when Edit Mode is active
        let editor_active = matches!(&self.active_view, ActiveView::Doc(d) if d.editor.is_some());
        if editor_active {
            let action = if let ActiveView::Doc(doc) = &mut self.active_view {
                doc.editor
                    .as_mut()
                    .map(|ed| ed.handle_key(key))
                    .unwrap_or(DocEditorAction::None)
            } else {
                DocEditorAction::None
            };
            match action {
                DocEditorAction::None => {}
                DocEditorAction::Toast(msg) => self.toast_info(msg),
                DocEditorAction::OpenLinkModal {
                    initial_text,
                    initial_url,
                    start_p,
                    start_c,
                    end_p,
                    end_c,
                } => {
                    self.hyperlink_modal.open_for(
                        &initial_text,
                        &initial_url,
                        start_p,
                        start_c,
                        end_p,
                        end_c,
                    );
                }
                DocEditorAction::RequestSaveNow => {
                    if has_failed_batch {
                        self.retry_failed_doc_flush(false);
                    } else {
                        self.enqueue_and_dispatch_doc_flush(false, false);
                    }
                }
                DocEditorAction::RequestDiscardFailed => {
                    if has_failed_batch {
                        self.confirm_modal.open_for(
                            "Discard Failed Save Batch",
                            "Discard the failed save batch and revert unsaved edits?",
                            true,
                            PendingConfirmAction::DiscardFailedBatch,
                        );
                    }
                }
                DocEditorAction::RequestDiscardAndExit => {
                    let is_dirty = matches!(
                        &self.active_view,
                        ActiveView::Doc(d) if d.editor.as_ref().is_some_and(|e| e.dirty)
                    );
                    if is_dirty {
                        self.confirm_modal.open_for(
                            "Discard Uncommitted Edits",
                            "Discard uncommitted edits in this editing session and return to Viewing?",
                            true,
                            PendingConfirmAction::DiscardEditSession,
                        );
                    } else {
                        let me = self.current_user().cloned();
                        if let ActiveView::Doc(doc) = &mut self.active_view {
                            doc.editor = None;
                            let mut dummy = HyperlinkRegistry::new();
                            doc.re_render(doc.last_render_width, me.as_ref(), &mut dummy);
                        }
                        self.toast_info("Returned to Viewing mode");
                    }
                }
                DocEditorAction::ToggleExitToViewing => {
                    let was_dirty = matches!(
                        &self.active_view,
                        ActiveView::Doc(d) if d.editor.as_ref().is_some_and(|e| e.dirty)
                    );
                    if was_dirty && !self.offline {
                        self.enqueue_and_dispatch_doc_flush(false, false);
                    }
                    let me = self.current_user().cloned();
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        doc.editor = None;
                        let mut dummy = HyperlinkRegistry::new();
                        doc.re_render(doc.last_render_width, me.as_ref(), &mut dummy);
                    }
                    self.toast_info(if was_dirty {
                        "Flushing edits & returned to Viewing"
                    } else {
                        "Returned to Viewing mode"
                    });
                }
                DocEditorAction::OpenTableMenu {
                    table_block_idx,
                    table_start_index,
                    row,
                    col,
                } => {
                    let (rspan, cspan) = match &self.active_view {
                        ActiveView::Doc(doc) => doc
                            .doc
                            .tabs
                            .get(doc.active_tab)
                            .and_then(|t| t.blocks.get(table_block_idx))
                            .and_then(|b| match b {
                                DocBlock::Table { rows, .. } => rows
                                    .get(row)
                                    .and_then(|rw| rw.get(col))
                                    .map(|c| (c.row_span, c.col_span)),
                                _ => None,
                            })
                            .unwrap_or((1, 1)),
                        _ => (1, 1),
                    };
                    self.table_menu_modal.open_for(
                        table_block_idx,
                        table_start_index,
                        row,
                        col,
                        rspan,
                        cspan,
                    );
                }
                DocEditorAction::MergeVisualTableCells {
                    table_block_idx,
                    table_start_index,
                    row,
                    col,
                    row_span,
                    col_span,
                } => {
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        if let Some(ed) = &mut doc.editor {
                            ed.apply_table_op(
                                TableStructuralOp::MergeCells {
                                    table_start_index,
                                    row_index: row,
                                    col_index: col,
                                    row_span,
                                    col_span,
                                },
                                Some(table_block_idx),
                            );
                        }
                    }
                    self.enqueue_and_dispatch_doc_flush(false, true);
                    self.toast_info(format!("Merging {row_span}×{col_span} table cells..."));
                }
                DocEditorAction::OpenInsertTableModal => {
                    self.insert_table_modal.open_default();
                }
                DocEditorAction::PassthroughSearch => {
                    self.page_search_active = true;
                    self.page_search_input.clear();
                    self.page_search_input.set_mode(ViMode::Insert);
                }
                DocEditorAction::PassthroughSearchNext(fwd) => {
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        doc.next_search_match(fwd);
                        doc.sync_editor_cursor_from_rendered();
                    }
                }
                DocEditorAction::PassthroughWordSearch(fwd) => {
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        if let Some(word) = doc.word_under_cursor() {
                            let count = doc.run_search(&word, fwd, true);
                            doc.sync_editor_cursor_from_rendered();
                            let sym = if fwd { "*" } else { "#" };
                            self.toast_info(format!("{sym}{word}{sym} — {count} matches"));
                        }
                    }
                }
                DocEditorAction::PassthroughCommentStep(fwd) => {
                    let me = self.current_user().cloned();
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        doc.step_comment_thread(fwd, me.as_ref());
                    }
                }
            }
            return;
        }

        // Handle Tabs & Outline modal first
        let outline_open = matches!(&self.active_view, ActiveView::Doc(d) if d.outline_modal.open);
        if outline_open {
            let me = self.current_user().cloned();
            if let ActiveView::Doc(doc) = &mut self.active_view {
                match doc.outline_modal.handle_key(key) {
                    OutlineModalAction::SelectTab(idx) => doc.switch_tab(idx, me.as_ref()),
                    OutlineModalAction::JumpHeading(b_idx) => {
                        doc.unfold_enclosing_headings(b_idx, me.as_ref());
                        doc.jump_to_block(b_idx);
                    }
                    OutlineModalAction::Close | OutlineModalAction::None => {}
                }
            }
            return;
        }

        let me = self.current_user().cloned();
        let in_comments = matches!(
            &self.active_view,
            ActiveView::Doc(d) if d.pane_mode == DocPaneMode::CommentsSplit
        );

        // Pending `f<ch>` character find in Doc mode
        let pending_find = matches!(&self.active_view, ActiveView::Doc(d) if d.pending_find_char);
        if pending_find {
            if let ActiveView::Doc(doc) = &mut self.active_view {
                doc.pending_find_char = false;
                if let KeyCode::Char(ch) = key.code {
                    doc.find_char(ch, true);
                    self.last_cursor_move = Instant::now();
                }
            }
            return;
        }

        // `g` chords: `gg`, `gt`, `gT`
        if self.pending_g_chord {
            self.pending_g_chord = false;
            if let ActiveView::Doc(doc) = &mut self.active_view {
                match key.code {
                    KeyCode::Char('g') => {
                        if in_comments {
                            doc.comments_sidebar.scroll = 0;
                        } else {
                            doc.cursor_line = 0;
                            doc.clamp_cursor_to_selectable();
                            doc.sync_comment_to_cursor();
                            self.last_cursor_move = Instant::now();
                        }
                        return;
                    }
                    KeyCode::Char('t') if doc.doc.tabs.len() > 1 => {
                        let next = (doc.active_tab + 1) % doc.doc.tabs.len();
                        doc.switch_tab(next, me.as_ref());
                        return;
                    }
                    KeyCode::Char('T') if doc.doc.tabs.len() > 1 => {
                        let prev = (doc.active_tab + doc.doc.tabs.len() - 1) % doc.doc.tabs.len();
                        doc.switch_tab(prev, me.as_ref());
                        return;
                    }
                    _ => {}
                }
            }
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        self.last_cursor_move = Instant::now();

        match key.code {
            KeyCode::Esc => {
                if has_failed_batch {
                    self.toast_warning(
                        "Save failed — press C-↵ to retry or C-x to discard before leaving",
                    );
                    return;
                }
                let mut should_back = false;
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.visual != DocVisualMode::None {
                        doc.visual = DocVisualMode::None;
                    } else if in_comments && doc.comments_sidebar.search_query.is_some() {
                        doc.comments_sidebar.search_query = None;
                    } else if doc.search_query.is_some() {
                        doc.search_query = None;
                        doc.search_spans.clear();
                    } else {
                        should_back = true;
                    }
                }
                if should_back {
                    if self.single_file_mode {
                        self.exit_modal.open();
                    } else {
                        self.return_to_dashboard();
                    }
                }
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    let file = doc.file.clone();
                    let opened = self.open_file_in_new_tab(file);
                    if opened && !self.single_file_mode {
                        self.return_to_dashboard();
                    }
                }
            }
            // C-s in Reader mode toggles Drive Star
            KeyCode::Char('s') if ctrl => {
                self.toggle_star_active_doc();
            }
            // Tab / Shift+Tab 3-state ring with < 60 col toast & OpenOnly -> OpenAndResolved upgrade
            KeyCode::Tab | KeyCode::BackTab => {
                if self.last_term_width < 60 {
                    self.toast_warning("Terminal < 60 cols — widen window to view Comments split");
                    return;
                }
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let was_full = doc.pane_mode == DocPaneMode::DocFullWidth;
                    doc.user_overrode_pane = true;
                    doc.pane_mode = if key.code == KeyCode::Tab {
                        doc.pane_mode.next()
                    } else {
                        doc.pane_mode.prev()
                    };
                    if was_full && doc.pane_mode != DocPaneMode::DocFullWidth {
                        if doc.comment_cfg.base == CommentBaseFilter::Hidden {
                            doc.comment_cfg.base = CommentBaseFilter::OpenOnly;
                            doc.recompute_comment_views(me.as_ref());
                        }
                        if doc.displayed_comments.is_empty()
                            && doc.comment_cfg.base == CommentBaseFilter::OpenOnly
                            && doc.comments.iter().any(|c| !c.deleted && c.resolved)
                        {
                            doc.comment_cfg.base = CommentBaseFilter::OpenAndResolved;
                            doc.recompute_comment_views(me.as_ref());
                            self.toast_info("Showing resolved comments (no open comments)");
                        }
                    }
                }
            }
            // J / K: step next/prev visible comment thread from EITHER column!
            KeyCode::Char('J') => {
                self.focused_ai_thread_id = None;
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if !doc.step_comment_thread(true, me.as_ref()) {
                        self.toast_info("No visible comment threads");
                    }
                }
            }
            KeyCode::Char('K') => {
                self.focused_ai_thread_id = None;
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if !doc.step_comment_thread(false, me.as_ref()) {
                        self.toast_info("No visible comment threads");
                    }
                }
            }
            // Vertical scroll / motion (pure scroll in Comments focus, Vim cursor in Doc focus!)
            KeyCode::Char('j') | KeyCode::Down => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar.scroll_by(1);
                    } else {
                        doc.move_vertical(1);
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar.scroll_by(-1);
                    } else {
                        doc.move_vertical(-1);
                    }
                }
            }
            KeyCode::Char('d') if ctrl || key.modifiers.is_empty() => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar.scroll_by(10);
                    } else {
                        let step = doc.half_page_lines();
                        doc.move_vertical(step);
                    }
                }
            }
            KeyCode::Char('u') if ctrl || key.modifiers.is_empty() => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar.scroll_by(-10);
                    } else {
                        let step = doc.half_page_lines();
                        doc.move_vertical(-step);
                    }
                }
            }
            KeyCode::Char('f') if ctrl => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        let step = ((doc.comments_sidebar.view_height * 4) / 5).max(1) as isize;
                        doc.comments_sidebar.scroll_by(step);
                    } else {
                        let step = doc.page_lines();
                        doc.move_vertical(step);
                    }
                }
            }
            KeyCode::Char('b') if ctrl => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        let step = ((doc.comments_sidebar.view_height * 4) / 5).max(1) as isize;
                        doc.comments_sidebar.scroll_by(-step);
                    } else {
                        let step = doc.page_lines();
                        doc.move_vertical(-step);
                    }
                }
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        let step = ((doc.comments_sidebar.view_height * 4) / 5).max(1) as isize;
                        doc.comments_sidebar.scroll_by(step);
                    } else {
                        let step = doc.page_lines();
                        doc.move_vertical(step);
                    }
                }
            }
            KeyCode::PageUp => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        let step = ((doc.comments_sidebar.view_height * 4) / 5).max(1) as isize;
                        doc.comments_sidebar.scroll_by(-step);
                    } else {
                        let step = doc.page_lines();
                        doc.move_vertical(-step);
                    }
                }
            }
            KeyCode::Home => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar.scroll = 0;
                    } else {
                        doc.cursor_line = 0;
                        doc.clamp_cursor_to_selectable();
                        doc.sync_comment_to_cursor();
                    }
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        let max_s = doc
                            .comments_sidebar
                            .total_lines
                            .saturating_sub(doc.comments_sidebar.view_height.max(1));
                        doc.comments_sidebar.scroll = max_s;
                    } else {
                        doc.cursor_line = doc.rendered.lines.len().saturating_sub(1);
                        doc.clamp_cursor_to_selectable();
                        doc.sync_comment_to_cursor();
                    }
                }
            }
            KeyCode::Char('g') => {
                self.pending_g_chord = true;
            }
            // Horizontal Vim motions & character find (Doc focus)
            KeyCode::Char('h') | KeyCode::Left if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_left();
                }
            }
            KeyCode::Char('l') | KeyCode::Right if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_right();
                }
            }
            KeyCode::Char('0') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_line_start_zero();
                }
            }
            KeyCode::Char('^') | KeyCode::Char('_') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_first_non_blank();
                }
            }
            KeyCode::Char('$') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_line_end();
                }
            }
            KeyCode::Char('w') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_word_forward(false);
                }
            }
            KeyCode::Char('W') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_word_forward(true);
                }
            }
            KeyCode::Char('b') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_word_backward(false);
                }
            }
            KeyCode::Char('B') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_word_backward(true);
                }
            }
            KeyCode::Char('e') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_word_end(false);
                }
            }
            KeyCode::Char('E') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_word_end(true);
                }
            }
            KeyCode::Char('%') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.jump_matching_bracket();
                }
            }
            KeyCode::Char('{') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.jump_paragraph(false);
                }
            }
            KeyCode::Char('}') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.jump_paragraph(true);
                }
            }
            KeyCode::Char('-') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_line_first_non_blank(-1);
                }
            }
            KeyCode::Char('+') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.move_line_first_non_blank(1);
                }
            }
            KeyCode::Char('f') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.pending_find_char = true;
                }
            }
            KeyCode::Char(';') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(ch) = doc.last_find {
                        doc.find_char(ch, true);
                    }
                }
            }
            KeyCode::Char(',') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(ch) = doc.last_find {
                        doc.find_char(ch, false);
                    }
                }
            }
            // H / L: horizontal pan ±8 cols in Doc, or jump top/bottom of selected thread in Comments
            KeyCode::Char('H') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar
                            .scroll_to_thread_edge(doc.comment_cursor, false);
                    } else {
                        doc.pan_horizontal(-8);
                    }
                }
            }
            KeyCode::Char('L') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comments_sidebar
                            .scroll_to_thread_edge(doc.comment_cursor, true);
                    } else {
                        doc.pan_horizontal(8);
                    }
                }
            }
            // Visual mode
            KeyCode::Char('v') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.visual = match doc.visual {
                        DocVisualMode::Char { .. } => DocVisualMode::None,
                        _ => DocVisualMode::Char {
                            anchor_line: doc.cursor_line,
                            anchor_col: doc.cursor_col,
                        },
                    };
                }
            }
            KeyCode::Char('V') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.visual = match doc.visual {
                        DocVisualMode::Line { .. } => DocVisualMode::None,
                        _ => DocVisualMode::Line {
                            anchor_line: doc.cursor_line,
                        },
                    };
                }
            }
            // Prose width adjustment (`[` / `]`) & Document sub-tabs (`<` / `>`)
            KeyCode::Char('[') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.adjust_prose_width(-8, me.as_ref());
                    let w = doc.prose_width;
                    self.toast_info(format!("Document width: {w} cols"));
                }
            }
            KeyCode::Char(']') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.adjust_prose_width(8, me.as_ref());
                    let w = doc.prose_width;
                    self.toast_info(format!("Document width: {w} cols"));
                }
            }
            KeyCode::Char('<') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.doc.tabs.len() > 1 {
                        let prev = (doc.active_tab + doc.doc.tabs.len() - 1) % doc.doc.tabs.len();
                        doc.switch_tab(prev, me.as_ref());
                    }
                }
            }
            KeyCode::Char('>') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.doc.tabs.len() > 1 {
                        let next = (doc.active_tab + 1) % doc.doc.tabs.len();
                        doc.switch_tab(next, me.as_ref());
                    }
                }
            }
            // Refresh open doc + comments (`R`)
            KeyCode::Char('R') => {
                if self.offline {
                    self.toast_warning("Offline mode — cannot refresh");
                } else if let ActiveView::Doc(doc) = &self.active_view {
                    let file = doc.file.clone();
                    let rev = doc.doc.revision_id.clone();
                    self.toast_info("Checking for updates...");
                    self.spawn_fetch_doc(file, rev, false);
                }
            }
            // Enter: in Comments jump to anchor & focus Doc; in Doc on image row open Zoom Viewer!
            KeyCode::Enter => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.sync_cursor_to_comment(me.as_ref());
                        doc.pane_mode = DocPaneMode::DocSplit;
                    } else if let Some(obj_id) = doc
                        .rendered
                        .lines
                        .get(doc.cursor_line)
                        .and_then(|l| l.image_object_id.clone())
                    {
                        if let Some(tab) = doc.doc.tabs.get(doc.active_tab) {
                            self.image_zoom_modal
                                .open_with(tab.images.clone(), Some(&obj_id));
                        }
                    }
                }
            }
            // `t`: fold heading (fall through to selected comment thread fold) / `T` toggle all comments
            KeyCode::Char('t') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        if let Some(item) = doc.displayed_comments.get(doc.comment_cursor).cloned()
                        {
                            doc.comments_sidebar.toggle_thread_fold(&item, true);
                        }
                    } else if !doc.toggle_fold_at_cursor(me.as_ref()) {
                        if let Some(item) = doc.displayed_comments.get(doc.comment_cursor).cloned()
                        {
                            doc.comments_sidebar.toggle_thread_fold(&item, false);
                        } else {
                            self.toast_info("Move to a heading line to fold/unfold (`t`)");
                        }
                    }
                }
            }
            KeyCode::Char('T') if in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let items = doc.displayed_comments.clone();
                    doc.comments_sidebar.toggle_all_folds(&items);
                }
            }
            // `o`: Visual swap ends, OR open upgraded Tabs & Outline modal!
            KeyCode::Char('o') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if !in_comments && doc.visual != DocVisualMode::None {
                        doc.swap_visual_ends();
                    } else {
                        let parsed = doc.doc.clone();
                        let active_tab = doc.active_tab;
                        let cur_block = doc
                            .rendered
                            .lines
                            .get(doc.cursor_line)
                            .map(|l| l.block_idx)
                            .unwrap_or(0);
                        doc.outline_modal.open_for(&parsed, active_tab, cur_block);
                    }
                }
            }
            // `O`: Link Picker (includes comment URLs, prioritizes cursor line / selected comment)
            KeyCode::Char('O') => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    let links = doc.all_links_prioritized();
                    if links.is_empty() {
                        self.toast_info("No links found in this document or comments");
                    } else {
                        self.link_picker.open_with_links(links);
                    }
                }
            }
            // `y` / `Y`
            KeyCode::Char('y') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let txt = if in_comments {
                        doc.selected_comment()
                            .map(|c| c.content.clone())
                            .unwrap_or_default()
                    } else {
                        let t = doc.selected_or_line_text();
                        doc.visual = DocVisualMode::None;
                        t
                    };
                    if !txt.is_empty() {
                        let _ = copy_to_clipboard(&txt);
                        self.toast_success("Yanked text to clipboard (OSC 52)");
                    }
                }
            }
            KeyCode::Char('Y') => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    let md = format!("[{}]({})", doc.file.name, doc.file.web_url());
                    let _ = copy_to_clipboard(&md);
                    self.toast_success("Copied Markdown link to clipboard (OSC 52)");
                }
            }
            // `/` live incremental search (Doc or Comments)
            KeyCode::Char('/') => {
                self.page_search_active = true;
                self.page_search_input.clear();
                self.page_search_input.set_mode(ViMode::Insert);
            }
            // `n` / `N` in Doc = search match jump; `n` / `p` in Comments = step root/reply messages
            KeyCode::Char('n') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        if let Some(c) = doc.selected_comment().cloned() {
                            doc.comments_sidebar.step_message(&c, true);
                        }
                    } else {
                        doc.next_search_match(true);
                    }
                }
            }
            KeyCode::Char('N') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.next_search_match(false);
                }
            }
            KeyCode::Char('*') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(word) = doc.word_under_cursor() {
                        let count = doc.run_search(&word, true, true);
                        self.toast_info(format!("*{word}* — {count} matches"));
                    }
                }
            }
            KeyCode::Char('#') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(word) = doc.word_under_cursor() {
                        let count = doc.run_search(&word, false, true);
                        self.toast_info(format!("#{word}# — {count} matches"));
                    }
                }
            }
            // `e` / `E` in Comments: expand/collapse long messages (> 12 lines)
            KeyCode::Char('e') if in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(c) = doc.selected_comment().cloned() {
                        doc.comments_sidebar.toggle_expand_focused_msg(&c);
                    }
                }
            }
            KeyCode::Char('E') if in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(c) = doc.selected_comment().cloned() {
                        doc.comments_sidebar.toggle_expand_all_msgs(&c);
                    }
                }
            }
            // `C`: Comment Filter & Sort Modal!
            KeyCode::Char('C') => {
                let multi = matches!(&self.active_view, ActiveView::Doc(d) if d.doc.tabs.len() > 1);
                self.comment_filter_modal.open_for(multi);
            }
            // `c`: Create comment (Visual = selection quote, Doc Normal = paragraph quote, Comments = doc-level)
            KeyCode::Char('c') => {
                let mut opened = false;
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        self.comment_modal.open_new(None);
                    } else if doc.visual != DocVisualMode::None {
                        let quote = doc.selected_or_line_text();
                        doc.visual = DocVisualMode::None;
                        let q = if quote.is_empty() { None } else { Some(quote) };
                        self.comment_modal.open_new(q);
                    } else {
                        let quote = doc.cursor_paragraph_text();
                        let q = if quote.is_empty() { None } else { Some(quote) };
                        self.comment_modal.open_new(q);
                    }
                    opened = true;
                }
                if opened {
                    self.ensure_comments_sidebar_visible_for_inline(None);
                }
            }
            // `r`: Reply to focused `✦ AI` thread (when in Comments) OR selected Drive comment thread!
            KeyCode::Char('r') => {
                if in_comments && self.focused_ai_thread_id.is_some() {
                    self.open_ai_follow_up_for_focused();
                    return;
                }
                let reply_target = if let ActiveView::Doc(doc) = &self.active_view {
                    doc.selected_comment()
                        .map(|c| (c.id.clone(), c.author.display().to_string()))
                } else {
                    None
                };
                if let Some((cid, author)) = reply_target {
                    self.comment_modal.open_reply(cid.clone(), author);
                    self.ensure_comments_sidebar_visible_for_inline(Some(&cid));
                } else {
                    self.toast_info("No comment thread selected (`J`/`K` to select)");
                }
            }
            // `q` / `Q`: Ask ✦ AI (anchored to Visual selection or paragraph) / Cycle ✦ AI threads
            KeyCode::Char('q') => {
                self.open_ai_ask_composer();
            }
            KeyCode::Char('Q') => {
                self.cycle_focused_ai_thread();
            }
            // `w` / `W` in Comments on focused `✦ AI` thread: resume conversation in `kmux` split / tab
            KeyCode::Char('w') if in_comments && self.focused_ai_thread_id.is_some() => {
                self.resume_focused_ai_thread_in_kmux(false);
            }
            KeyCode::Char('W') if in_comments && self.focused_ai_thread_id.is_some() => {
                self.resume_focused_ai_thread_in_kmux(true);
            }
            // `D`: Delete focused `✦ AI` thread (in Comments) OR Resolve/Reopen Drive comment
            KeyCode::Char('D') => {
                if in_comments && self.focused_ai_thread_id.is_some() {
                    self.delete_focused_ai_thread();
                    return;
                }
                let target = if let ActiveView::Doc(doc) = &self.active_view {
                    doc.selected_comment()
                        .cloned()
                        .map(|c| (doc.file.id.clone(), c))
                } else {
                    None
                };
                if let Some((file_id, comment)) = target {
                    let (title, msg) = if comment.resolved {
                        ("Reopen Comment", "Reopen this resolved comment thread?")
                    } else {
                        ("Resolve Comment", "Mark this comment thread as resolved?")
                    };
                    self.confirm_modal.open_for(
                        title,
                        msg,
                        false,
                        PendingConfirmAction::ResolveToggle { file_id, comment },
                    );
                } else {
                    self.toast_info("No comment thread selected");
                }
            }
            // `X`: Delete focused `✦ AI` thread (in Comments) OR own reply/comment thread
            KeyCode::Char('X') => {
                if in_comments && self.focused_ai_thread_id.is_some() {
                    self.delete_focused_ai_thread();
                    return;
                }
                self.trigger_delete_own_comment_or_reply();
            }
            // `P`: Open Zoomable Image Viewer!
            KeyCode::Char('P') => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    if let Some(tab) = doc.doc.tabs.get(doc.active_tab) {
                        if tab.images.is_empty() {
                            self.toast_info("No embedded images in this tab");
                        } else {
                            let cur_obj = doc
                                .rendered
                                .lines
                                .get(doc.cursor_line)
                                .and_then(|l| l.image_object_id.as_deref());
                            self.image_zoom_modal.open_with(tab.images.clone(), cur_obj);
                        }
                    }
                }
            }
            // `z`: Snooze / Quick-unsnooze on DocPage
            KeyCode::Char('z') => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    let file = doc.file.clone();
                    self.trigger_snooze_for_files(vec![file]);
                }
            }
            // `p`: in Comments = prev message; in Doc = Sharing & Permissions modal
            KeyCode::Char('p') => {
                if in_comments {
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        if let Some(c) = doc.selected_comment().cloned() {
                            doc.comments_sidebar.step_message(&c, false);
                        }
                    }
                } else if let ActiveView::Doc(doc) = &self.active_view {
                    let file = doc.file.clone();
                    self.open_sharing_modal(file);
                }
            }
            // `i`: in Comments = edit your own comment/reply (with picker if multiple); in Doc = Edit Mode (Insert)
            KeyCode::Char('i') if in_comments => {
                self.trigger_edit_own_comment_or_reply();
            }
            KeyCode::Char('M') | KeyCode::Char('i') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let start_insert = key.code == KeyCode::Char('i');
                    let had_visual = doc.visual != DocVisualMode::None;
                    doc.enter_edit_mode(start_insert);
                    self.toast_info(if self.offline {
                        "Edit Mode (offline preview — changes stay local)"
                    } else if had_visual {
                        "Edit Mode (VISUAL) · C-b/i/`/k format · M viewing"
                    } else if start_insert {
                        "Edit Mode (INSERT) · C-↵ save · M viewing · C-q discard"
                    } else {
                        "Edit Mode (NORMAL) · i insert · t table · C-↵ save · M viewing"
                    });
                }
            }
            KeyCode::Char('I') => {
                if self.offline {
                    self.toast_warning("Offline mode — external editor sync disabled");
                } else if has_failed_batch {
                    self.toast_warning("Resolve failed save batch (C-↵ / C-x) first");
                } else if let ActiveView::Doc(doc) = &self.active_view {
                    let cursor_block_idx = doc
                        .rendered
                        .lines
                        .get(doc.cursor_line)
                        .map(|l| l.block_idx)
                        .unwrap_or(0);
                    self.pending_external_editor = Some(PendingExternalEditor {
                        file_id: doc.file.id.clone(),
                        active_tab: doc.active_tab,
                        cursor_block_idx,
                    });
                }
            }
            _ => {}
        }
    }

    fn toggle_star_active_doc(&mut self) {
        if self.offline {
            self.toast_warning("Cannot update star in offline mode");
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let (file_id, prev_starred, new_starred) = match &mut self.active_view {
            ActiveView::Doc(doc) => {
                let prev = doc.file.starred;
                doc.file.starred = !prev;
                let mut f = doc.file.clone();
                f.starred = !prev;
                self.cache.upsert_file(f);
                (doc.file.id.clone(), prev, !prev)
            }
            ActiveView::Sheet(sheet) => {
                let prev = sheet.file.starred;
                sheet.file.starred = !prev;
                let mut f = sheet.file.clone();
                f.starred = !prev;
                self.cache.upsert_file(f);
                (sheet.file.id.clone(), prev, !prev)
            }
            _ => return,
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients.drive.set_starred(&file_id, new_starred).await {
                Ok(updated) => {
                    let _ = tx.send(BgEvent::FileUpdated(updated));
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::StarUpdateFailed {
                        file_id,
                        revert_starred: prev_starred,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
        self.toast_info(if new_starred {
            "Starred document"
        } else {
            "Removed star"
        });
    }

    fn trigger_edit_own_comment_or_reply(&mut self) {
        let (selected, focused_idx, explicitly_focused) = match &self.active_view {
            ActiveView::Doc(doc) => (
                doc.selected_comment().cloned(),
                doc.comments_sidebar.selected_msg_idx,
                doc.comments_sidebar.msg_explicitly_focused,
            ),
            ActiveView::Sheet(sheet) => (
                sheet.selected_comment().cloned(),
                sheet.comments_sidebar.selected_msg_idx,
                sheet.comments_sidebar.msg_explicitly_focused,
            ),
            ActiveView::Dashboard => return,
        };
        let Some(c) = selected else {
            self.toast_info("No comment thread selected");
            return;
        };
        let active_replies: Vec<_> = c.replies.iter().filter(|r| !r.deleted).collect();

        // Only jump straight to a specific post when the user explicitly stepped to it via `n`/`p`!
        // Otherwise, if the user owns both the root comment AND >=1 reply, open `CommentPostPickerModal`.
        if explicitly_focused {
            if focused_idx == 0 && c.author.me {
                self.comment_modal.open_edit(c.id.clone(), &c.content);
                return;
            }
            if focused_idx > 0 {
                if let Some(reply) = active_replies.get(focused_idx - 1) {
                    if reply.author.me && !reply.content.trim().is_empty() {
                        self.comment_modal.open_edit_reply(
                            c.id.clone(),
                            reply.id.clone(),
                            &reply.content,
                        );
                        return;
                    }
                }
            }
        }

        // Otherwise gather all editable posts authored by you in this thread
        let mut editable = Vec::new();
        if c.author.me {
            editable.push(EditablePost {
                comment_id: c.id.clone(),
                reply_id: None,
                preview: crate::ui::dashboard::truncate_str(c.content.trim(), 42),
                full_content: c.content.clone(),
            });
        }
        for r in &active_replies {
            if r.author.me && !r.content.trim().is_empty() {
                editable.push(EditablePost {
                    comment_id: c.id.clone(),
                    reply_id: Some(r.id.clone()),
                    preview: crate::ui::dashboard::truncate_str(r.content.trim(), 42),
                    full_content: r.content.clone(),
                });
            }
        }
        match editable.len() {
            0 => self.toast_warning("You can only edit your own comments or replies"),
            1 => {
                let p = editable.into_iter().next().unwrap();
                if let Some(rid) = p.reply_id {
                    self.comment_modal
                        .open_edit_reply(p.comment_id, rid, &p.full_content);
                } else {
                    self.comment_modal.open_edit(p.comment_id, &p.full_content);
                }
            }
            _ => self.post_picker_modal.open_with(editable),
        }
    }

    fn trigger_delete_own_comment_or_reply(&mut self) {
        let (file_id, selected, focused_idx) = match &self.active_view {
            ActiveView::Doc(doc) => (
                doc.file.id.clone(),
                doc.selected_comment().cloned(),
                doc.comments_sidebar.selected_msg_idx,
            ),
            ActiveView::Sheet(sheet) => (
                sheet.file.id.clone(),
                sheet.selected_comment().cloned(),
                sheet.comments_sidebar.selected_msg_idx,
            ),
            ActiveView::Dashboard => return,
        };
        let Some(c) = selected else {
            self.toast_info("No comment thread selected");
            return;
        };
        let active_replies: Vec<_> = c.replies.iter().filter(|r| !r.deleted).collect();

        // 1. Focused reply authored by you
        if focused_idx > 0 {
            if let Some(r) = active_replies.get(focused_idx - 1) {
                if r.author.me {
                    self.confirm_modal.open_for(
                        "Delete Reply",
                        "Permanently delete your selected reply?",
                        true,
                        PendingConfirmAction::DeleteReply {
                            file_id,
                            comment_id: c.id.clone(),
                            reply_id: r.id.clone(),
                        },
                    );
                    return;
                }
            }
        }
        // 2. Latest reply authored by you (if any)
        if let Some(r) = active_replies.iter().rev().find(|r| r.author.me) {
            self.confirm_modal.open_for(
                "Delete Reply",
                "Permanently delete your latest reply in this thread?",
                true,
                PendingConfirmAction::DeleteReply {
                    file_id,
                    comment_id: c.id.clone(),
                    reply_id: r.id.clone(),
                },
            );
            return;
        }
        // 3. Root comment authored by you
        if c.author.me {
            self.confirm_modal.open_for(
                "Delete Comment Thread",
                "Permanently delete your comment thread?",
                true,
                PendingConfirmAction::DeleteComment {
                    file_id,
                    comment_id: c.id.clone(),
                },
            );
            return;
        }
        self.toast_warning("You can only delete your own comments or replies");
    }

    fn apply_sheet_table_action(&mut self, act: SheetTableMenuAction) {
        let mut should_flush = false;
        let msg = if let ActiveView::Sheet(sheet) = &mut self.active_view {
            let (r1, c1, r2, c2) = sheet.selection_bounds();
            let cur_r = sheet.cursor_row;
            let cur_c = sheet.cursor_col;
            match act {
                SheetTableMenuAction::InsertRowBelow => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let target = (cur_r + 1).min(grid.rows.len());
                        grid.rows.insert(target, Vec::new());
                        if grid.row_hidden.len() < target {
                            grid.row_hidden.resize(target, false);
                        }
                        grid.row_hidden.insert(target, false);
                        grid.loaded_rows += 1;
                        grid.total_rows += 1;
                        sheet.pending_batch.queue_insert_row(grid.sheet_id, target);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    Some("Inserted row below (auto-saving)")
                }
                SheetTableMenuAction::InsertRowAbove => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let target = cur_r.min(grid.rows.len());
                        grid.rows.insert(target, Vec::new());
                        if grid.row_hidden.len() < target {
                            grid.row_hidden.resize(target, false);
                        }
                        grid.row_hidden.insert(target, false);
                        grid.loaded_rows += 1;
                        grid.total_rows += 1;
                        sheet.pending_batch.queue_insert_row(grid.sheet_id, target);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    Some("Inserted row above (auto-saving)")
                }
                SheetTableMenuAction::DeleteRow => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        if cur_r < grid.rows.len() {
                            grid.rows.remove(cur_r);
                            if cur_r < grid.row_hidden.len() {
                                grid.row_hidden.remove(cur_r);
                            }
                            grid.loaded_rows = grid.loaded_rows.saturating_sub(1);
                            grid.total_rows = grid.total_rows.saturating_sub(1).max(1);
                        }
                        sheet.pending_batch.queue_delete_row(grid.sheet_id, cur_r);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    Some("Deleted current row (auto-saving)")
                }
                SheetTableMenuAction::InsertColRight => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let target = cur_c + 1;
                        for row in &mut grid.rows {
                            if target <= row.len() {
                                row.insert(target, Default::default());
                            }
                        }
                        if target <= grid.col_hidden.len() {
                            grid.col_hidden.insert(target, false);
                        }
                        grid.total_cols += 1;
                        sheet.pending_batch.queue_insert_col(grid.sheet_id, target);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    Some("Inserted column right (auto-saving)")
                }
                SheetTableMenuAction::InsertColLeft => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let target = cur_c;
                        for row in &mut grid.rows {
                            if target <= row.len() {
                                row.insert(target, Default::default());
                            }
                        }
                        if target <= grid.col_hidden.len() {
                            grid.col_hidden.insert(target, false);
                        }
                        grid.total_cols += 1;
                        sheet.pending_batch.queue_insert_col(grid.sheet_id, target);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    Some("Inserted column left (auto-saving)")
                }
                SheetTableMenuAction::DeleteCol => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        for row in &mut grid.rows {
                            if cur_c < row.len() {
                                row.remove(cur_c);
                            }
                        }
                        if cur_c < grid.col_hidden.len() {
                            grid.col_hidden.remove(cur_c);
                        }
                        grid.total_cols = grid.total_cols.saturating_sub(1).max(1);
                        sheet.pending_batch.queue_delete_col(grid.sheet_id, cur_c);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    Some("Deleted current column (auto-saving)")
                }
                SheetTableMenuAction::Merge => {
                    if sheet.merge_selection() {
                        Some("Merged selected range (auto-saving)")
                    } else {
                        Some("Select a multi-cell range (`v`) to merge")
                    }
                }
                SheetTableMenuAction::Unmerge => {
                    sheet.unmerge_selection();
                    Some("Unmerged selection (auto-saving)")
                }
                SheetTableMenuAction::SortAsc | SheetTableMenuAction::SortDesc => {
                    let asc = act == SheetTableMenuAction::SortAsc;
                    if let Some(grid) = sheet.workbook.active() {
                        let (sr1, sc1, sr2, sc2) = if sheet.visual_anchor.is_some() {
                            (r1, c1, r2, c2)
                        } else {
                            let start_r = grid.frozen_rows.min(grid.last_populated_row());
                            (
                                start_r,
                                0,
                                grid.last_populated_row().max(start_r),
                                grid.last_populated_col(),
                            )
                        };
                        sheet.pending_batch.queue_sort_range(
                            grid.sheet_id,
                            sr1,
                            sc1,
                            sr2,
                            sc2,
                            cur_c,
                            asc,
                        );
                        sheet.last_edit_at = Some(Instant::now());
                        should_flush = true;
                    }
                    if asc {
                        Some("Sorting ascending (reloading evaluated grid)...")
                    } else {
                        Some("Sorting descending (reloading evaluated grid)...")
                    }
                }
                SheetTableMenuAction::FreezeRows => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let target = cur_r + 1;
                        let new_f = if grid.frozen_rows == target {
                            0
                        } else {
                            target
                        };
                        grid.frozen_rows = new_f;
                        let fc = grid.frozen_cols;
                        sheet.pending_batch.queue_freeze(grid.sheet_id, new_f, fc);
                        sheet.last_edit_at = Some(Instant::now());
                        if new_f == 0 {
                            Some("Unfroze all rows")
                        } else {
                            Some("Froze rows up to cursor")
                        }
                    } else {
                        None
                    }
                }
                SheetTableMenuAction::FreezeCols => {
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let target = cur_c + 1;
                        let new_f = if grid.frozen_cols == target {
                            0
                        } else {
                            target
                        };
                        grid.frozen_cols = new_f;
                        let fr = grid.frozen_rows;
                        sheet.pending_batch.queue_freeze(grid.sheet_id, fr, new_f);
                        sheet.last_edit_at = Some(Instant::now());
                        if new_f == 0 {
                            Some("Unfroze all columns")
                        } else {
                            Some("Froze columns up to cursor")
                        }
                    } else {
                        None
                    }
                }
                SheetTableMenuAction::None | SheetTableMenuAction::Close => None,
            }
        } else {
            None
        };
        if let Some(m) = msg {
            self.toast_info(m);
        }
        if should_flush {
            self.spawn_flush_active_sheet();
        }
    }

    fn open_sheet_cell_editor(
        &mut self,
        cursor_at_start: bool,
        clear_existing: bool,
        allow_interactive_widgets: bool,
    ) {
        let can_edit = matches!(
            &self.active_view,
            ActiveView::Sheet(s) if s.can_edit() || self.offline
        );
        if !can_edit {
            self.toast_warning("Read-only spreadsheet — you do not have edit permissions");
            return;
        }
        if let ActiveView::Sheet(sheet) = &mut self.active_view {
            sheet.editing = true;
            let (r, c) = sheet
                .workbook
                .active()
                .map(|g| g.anchor_of(sheet.cursor_row, sheet.cursor_col))
                .unwrap_or((sheet.cursor_row, sheet.cursor_col));
            if allow_interactive_widgets && !clear_existing {
                if let Some(cell) = sheet.workbook.active().and_then(|g| g.cell(r, c)) {
                    if cell.is_checkbox() {
                        let next_val = if cell.checkbox_checked() {
                            "FALSE"
                        } else {
                            "TRUE"
                        };
                        sheet.apply_cell_edits(vec![(r, c, next_val.to_string())]);
                        self.toast_info(format!("Toggled checkbox → {next_val}"));
                        return;
                    }
                    if let Some(opts) = cell.dropdown_options() {
                        let cur = cell.display_value();
                        self.dropdown_picker_modal.open_for(r, c, opts, &cur);
                        return;
                    }
                }
            }
            let val = sheet
                .workbook
                .active()
                .map(|g| g.editable_value(r, c))
                .unwrap_or_default();
            sheet
                .cell_editor
                .open_cell_with_opts(r, c, &val, cursor_at_start, clear_existing);
        }
    }

    fn handle_sheet_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // 1. Floating cell-anchored editor when open (Ctrl+C cancels cleanly without quitting!)
        let cell_ed_open = matches!(&self.active_view, ActiveView::Sheet(s) if s.cell_editor.open);
        if cell_ed_open {
            let action = if let ActiveView::Sheet(sheet) = &mut self.active_view {
                sheet.cell_editor.handle_key(key)
            } else {
                CellEditorAction::None
            };
            match action {
                CellEditorAction::Commit {
                    row,
                    col,
                    new_value,
                    move_after,
                } => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.apply_cell_edits(vec![(row, col, new_value)]);
                        match move_after {
                            CellCommitMove::Stay => {}
                            CellCommitMove::Down => sheet.move_cursor(1, 0),
                            CellCommitMove::Right => sheet.move_cursor(0, 1),
                            CellCommitMove::Left => sheet.move_cursor(0, -1),
                        }
                    }
                    self.maybe_load_active_sheet_chunk();
                }
                CellEditorAction::Cancel => {
                    self.toast_info("Cancelled cell edit");
                }
                CellEditorAction::None => {}
            }
            return;
        }

        let me = self.current_user().cloned();

        // 2. `:` Go-To Cell / Range / Tab prompt bar
        if self.sheet_goto_active {
            if key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')) {
                self.sheet_goto_active = false;
                self.sheet_goto_input.clear();
                return;
            }
            if key.code == KeyCode::Enter {
                let raw = self.sheet_goto_input.text().trim().to_string();
                self.sheet_goto_active = false;
                self.sheet_goto_input.clear();
                let sheet_names: Vec<String> = match &self.active_view {
                    ActiveView::Sheet(s) => {
                        s.workbook.sheets.iter().map(|g| g.title.clone()).collect()
                    }
                    _ => Vec::new(),
                };
                if let Some(target) = parse_goto_target(&raw, &sheet_names) {
                    let mut switched_msg = None;
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let target_sheet = match target {
                            GotoTarget::Cell { sheet_idx, .. }
                            | GotoTarget::Range { sheet_idx, .. } => sheet_idx,
                            GotoTarget::Row(_) => None,
                        };
                        if let Some(ti) = target_sheet {
                            if ti < sheet.workbook.sheets.len() {
                                let name = sheet.workbook.sheets[ti].title.clone();
                                sheet.switch_sheet(ti, me.as_ref());
                                switched_msg = Some(format!("Switched to tab \"{name}\""));
                            }
                        }
                        if let Some(grid) = sheet.workbook.active() {
                            let max_r = grid.total_rows.saturating_sub(1);
                            let max_c = grid.total_cols.saturating_sub(1);
                            match target {
                                GotoTarget::Range { r1, c1, r2, c2, .. } => {
                                    let r1 = r1.min(max_r);
                                    let c1 = c1.min(max_c);
                                    let r2 = r2.min(max_r);
                                    let c2 = c2.min(max_c);
                                    sheet.visual_anchor = Some((r1, c1));
                                    sheet.cursor_row = r2;
                                    sheet.cursor_col = c2;
                                }
                                GotoTarget::Cell { row, col, .. } => {
                                    sheet.visual_anchor = None;
                                    sheet.cursor_row = row.min(max_r);
                                    sheet.cursor_col = col.min(max_c);
                                }
                                GotoTarget::Row(r) => {
                                    sheet.visual_anchor = None;
                                    sheet.cursor_row = r.min(max_r);
                                }
                            }
                        }
                    }
                    if let Some(m) = switched_msg {
                        self.toast_info(m);
                    }
                    self.maybe_load_active_sheet_chunk();
                } else if !raw.is_empty() {
                    self.toast_warning(format!(
                        "Invalid target `{raw}` (try C34, A1:D10, 'Tab'!B2, or 42)"
                    ));
                }
                return;
            }
            let _ = self.sheet_goto_input.handle_key(key);
            return;
        }

        let in_comments = matches!(
            &self.active_view,
            ActiveView::Sheet(s) if s.pane_mode == SheetPaneMode::CommentsSplit
        );

        // 3. Live incremental `/` search (Grid cells + notes, or Comments sidebar)
        if self.page_search_active {
            if key.code == KeyCode::Esc {
                self.page_search_active = false;
                self.page_search_input.clear();
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if in_comments {
                        sheet.comments_sidebar.search_query = None;
                    } else {
                        sheet.search_query = None;
                        sheet.search_matches.clear();
                    }
                }
                return;
            }
            if key.code == KeyCode::Enter {
                let q = self.page_search_input.text().trim().to_string();
                self.page_search_active = false;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if in_comments {
                        sheet.comments_sidebar.search_query =
                            if q.is_empty() { None } else { Some(q.clone()) };
                        if !q.is_empty() {
                            if let Some(idx) = sheet.displayed_comments.iter().position(|d| {
                                crate::ui::comments::comment_matches_query(&d.comment, &q)
                            }) {
                                sheet.comment_cursor = idx;
                                sheet.comments_sidebar.scroll_to_thread(idx);
                            }
                        }
                    } else {
                        let count = sheet.run_search(&q);
                        self.toast_info(format!("Found {count} matching cell(s)"));
                    }
                }
                self.maybe_load_active_sheet_chunk();
                return;
            }
            match self.page_search_input.handle_key(key) {
                ViAction::Submit => {
                    let q = self.page_search_input.text().trim().to_string();
                    self.page_search_active = false;
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if in_comments {
                            sheet.comments_sidebar.search_query =
                                if q.is_empty() { None } else { Some(q) };
                        } else {
                            let count = sheet.run_search(&q);
                            self.toast_info(format!("Found {count} matching cell(s)"));
                        }
                    }
                    self.maybe_load_active_sheet_chunk();
                }
                ViAction::Escape => {
                    self.page_search_active = false;
                    self.page_search_input.clear();
                }
                _ => {
                    // Live incremental search highlighting as you type!
                    let q = self.page_search_input.text().trim().to_string();
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if in_comments {
                            sheet.comments_sidebar.search_query =
                                if q.is_empty() { None } else { Some(q) };
                        } else {
                            sheet.run_search(&q);
                        }
                    }
                }
            }
            return;
        }

        // 4. Global Sheet C-↵ (retry failed / flush pending), C-s (Star toggle in Viewing) & C-q (discard)
        if is_submit_key(key) {
            let (has_failed, has_pending, editing) = match &self.active_view {
                ActiveView::Sheet(s) => (
                    s.failed_batch.is_some(),
                    !s.pending_batch.is_empty(),
                    s.editing,
                ),
                _ => return,
            };
            if has_failed {
                self.retry_failed_sheet_flush();
            } else if has_pending {
                self.spawn_flush_active_sheet();
            } else if editing {
                self.toast_info("All edits already saved");
            }
            return;
        }
        if ctrl && key.code == KeyCode::Char('s') {
            let editing = matches!(&self.active_view, ActiveView::Sheet(s) if s.editing);
            if !editing {
                self.toggle_star_active_doc();
            }
            return;
        }

        if ctrl && key.code == KeyCode::Char('q') {
            let (has_failed, has_pending, editing) = match &self.active_view {
                ActiveView::Sheet(s) => (
                    s.failed_batch.is_some(),
                    !s.pending_batch.is_empty(),
                    s.editing,
                ),
                _ => return,
            };
            if has_failed {
                self.confirm_modal.open_for(
                    "Discard Failed Sheet Save",
                    "Discard the failed save batch and reload from Google Sheets?",
                    true,
                    PendingConfirmAction::DiscardSheetFailedBatch,
                );
            } else if editing && has_pending {
                self.confirm_modal.open_for(
                    "Discard Uncommitted Sheet Edits",
                    "Discard pending edits and return to Viewing mode?",
                    true,
                    PendingConfirmAction::DiscardSheetEditSession,
                );
            } else if editing {
                if let ActiveView::Sheet(s) = &mut self.active_view {
                    s.editing = false;
                }
                self.toast_info("Returned to Viewing mode");
            }
            return;
        }

        // 5. `g` chords: `gg`, `gt`, `gT`
        if self.pending_g_chord {
            self.pending_g_chord = false;
            let count = if let ActiveView::Sheet(s) = &mut self.active_view {
                s.count_prefix.take()
            } else {
                None
            };
            match key.code {
                KeyCode::Char('g') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if in_comments {
                            sheet.comments_sidebar.scroll = 0;
                        } else {
                            let target_r = count.map(|n| n.saturating_sub(1)).unwrap_or(0);
                            if let Some(grid) = sheet.workbook.active() {
                                sheet.cursor_row = target_r.min(grid.total_rows.saturating_sub(1));
                            }
                        }
                    }
                    self.maybe_load_active_sheet_chunk();
                    return;
                }
                KeyCode::Char('t') => {
                    if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                    {
                        self.spawn_flush_active_sheet();
                    }
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if sheet.workbook.sheets.len() > 1 {
                            let next =
                                (sheet.workbook.active_sheet + 1) % sheet.workbook.sheets.len();
                            sheet.switch_sheet(next, me.as_ref());
                        }
                    }
                    self.maybe_load_active_sheet_chunk();
                    return;
                }
                KeyCode::Char('T') => {
                    if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                    {
                        self.spawn_flush_active_sheet();
                    }
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let n = sheet.workbook.sheets.len();
                        if n > 1 {
                            let prev = (sheet.workbook.active_sheet + n - 1) % n;
                            sheet.switch_sheet(prev, me.as_ref());
                        }
                    }
                    self.maybe_load_active_sheet_chunk();
                    return;
                }
                _ => {}
            }
        }

        // 6. Count prefix accumulation (`1..9999`) in Grid focus!
        if !in_comments && !ctrl {
            if let KeyCode::Char(d @ '0'..='9') = key.code {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if d != '0' || sheet.count_prefix.is_some() {
                        let cur = sheet.count_prefix.unwrap_or(0);
                        let next = cur
                            .saturating_mul(10)
                            .saturating_add((d as u8 - b'0') as usize)
                            .min(9999);
                        sheet.count_prefix = Some(next);
                        return;
                    }
                }
            }
        }

        let explicit_count = if let ActiveView::Sheet(s) = &mut self.active_view {
            if key.code == KeyCode::Char('g') {
                s.count_prefix
            } else {
                s.count_prefix.take()
            }
        } else {
            None
        };
        let count = explicit_count.unwrap_or(1).max(1);
        let editing = matches!(&self.active_view, ActiveView::Sheet(s) if s.editing);
        let has_failed =
            matches!(&self.active_view, ActiveView::Sheet(s) if s.failed_batch.is_some());

        // 7. Shared & Comments-focus keys
        match key.code {
            KeyCode::Esc => {
                if has_failed {
                    self.toast_warning(
                        "Save failed — press C-↵ to retry or C-q to discard before leaving",
                    );
                    return;
                }
                let mut should_back = false;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.count_prefix.is_some() {
                        sheet.count_prefix = None;
                    } else if sheet.visual_anchor.is_some() {
                        sheet.visual_anchor = None;
                    } else if in_comments && sheet.comments_sidebar.search_query.is_some() {
                        sheet.comments_sidebar.search_query = None;
                    } else if sheet.search_query.is_some() {
                        sheet.search_query = None;
                        sheet.search_matches.clear();
                    } else {
                        should_back = true;
                    }
                }
                if should_back {
                    if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty())
                    {
                        self.spawn_flush_active_sheet();
                    }
                    if self.single_file_mode {
                        self.exit_modal.open();
                    } else {
                        self.return_to_dashboard();
                    }
                }
                return;
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                {
                    self.spawn_flush_active_sheet();
                }
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let file = sheet.file.clone();
                    let opened = self.open_file_in_new_tab(file);
                    if opened && !self.single_file_mode {
                        self.return_to_dashboard();
                    }
                }
                return;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let forward = key.code == KeyCode::Tab;
                if self.last_term_width < 60 {
                    self.toast_info("Terminal < 60 cols — comments sidebar hidden");
                    return;
                }
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let was_full = sheet.pane_mode == SheetPaneMode::GridFull;
                    sheet.user_overrode_pane = true;
                    sheet.pane_mode = if forward {
                        sheet.pane_mode.next()
                    } else {
                        sheet.pane_mode.prev()
                    };
                    if was_full && sheet.pane_mode != SheetPaneMode::GridFull {
                        if sheet.comment_cfg.base == CommentBaseFilter::Hidden {
                            sheet.comment_cfg.base = CommentBaseFilter::OpenOnly;
                            sheet.recompute_comment_views(me.as_ref());
                        }
                        if sheet.displayed_comments.is_empty()
                            && sheet.comment_cfg.base == CommentBaseFilter::OpenOnly
                            && sheet.comments.iter().any(|c| !c.deleted && c.resolved)
                        {
                            sheet.comment_cfg.base = CommentBaseFilter::OpenAndResolved;
                            sheet.recompute_comment_views(me.as_ref());
                        }
                    }
                }
                return;
            }
            // `J`/`K` step comment threads from EITHER column (auto-revealing & chunk-loading!)
            KeyCode::Char('J') => {
                self.focused_ai_thread_id = None;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.step_comment_thread(true, me.as_ref());
                    sheet
                        .comments_sidebar
                        .scroll_to_thread(sheet.comment_cursor);
                }
                self.maybe_load_active_sheet_chunk();
                return;
            }
            KeyCode::Char('K') => {
                self.focused_ai_thread_id = None;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.step_comment_thread(false, me.as_ref());
                    sheet
                        .comments_sidebar
                        .scroll_to_thread(sheet.comment_cursor);
                }
                self.maybe_load_active_sheet_chunk();
                return;
            }
            KeyCode::Char('C') => {
                let multi = matches!(&self.active_view, ActiveView::Sheet(s) if s.workbook.sheets.len() > 1);
                self.comment_filter_modal.open_for(multi);
                return;
            }
            KeyCode::Char('c') => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let q = if in_comments {
                        None
                    } else {
                        let val = sheet
                            .workbook
                            .active()
                            .map(|g| g.display_value(sheet.cursor_row, sheet.cursor_col))
                            .unwrap_or_default();
                        if val.trim().is_empty() {
                            None
                        } else {
                            Some(val)
                        }
                    };
                    self.comment_modal.open_new(q);
                    self.ensure_comments_sidebar_visible_for_inline(None);
                }
                return;
            }
            KeyCode::Char('r') if !ctrl => {
                if in_comments && self.focused_ai_thread_id.is_some() {
                    self.open_ai_follow_up_for_focused();
                    return;
                }
                let reply_target = if let ActiveView::Sheet(sheet) = &self.active_view {
                    sheet
                        .selected_comment()
                        .map(|c| (c.id.clone(), c.author.display().to_string()))
                } else {
                    None
                };
                if let Some((cid, author)) = reply_target {
                    self.comment_modal.open_reply(cid.clone(), author);
                    self.ensure_comments_sidebar_visible_for_inline(Some(&cid));
                } else {
                    self.toast_info("No comment selected to reply to");
                }
                return;
            }
            KeyCode::Char('q') if !ctrl => {
                self.open_ai_ask_composer();
                return;
            }
            KeyCode::Char('Q') if !ctrl => {
                self.cycle_focused_ai_thread();
                return;
            }
            KeyCode::Char('w') if in_comments && self.focused_ai_thread_id.is_some() => {
                self.resume_focused_ai_thread_in_kmux(false);
                return;
            }
            KeyCode::Char('W') if in_comments && self.focused_ai_thread_id.is_some() => {
                self.resume_focused_ai_thread_in_kmux(true);
                return;
            }
            KeyCode::Char('D') => {
                if in_comments && self.focused_ai_thread_id.is_some() {
                    self.delete_focused_ai_thread();
                    return;
                }
                let target = if let ActiveView::Sheet(sheet) = &self.active_view {
                    sheet
                        .selected_comment()
                        .cloned()
                        .map(|c| (sheet.file.id.clone(), c))
                } else {
                    None
                };
                if let Some((file_id, comment)) = target {
                    let title = if comment.resolved {
                        "Reopen Comment"
                    } else {
                        "Resolve Comment"
                    };
                    let msg = if comment.resolved {
                        "Reopen this comment thread?"
                    } else {
                        "Mark this comment thread as resolved?"
                    };
                    self.confirm_modal.open_for(
                        title,
                        msg,
                        false,
                        PendingConfirmAction::ResolveToggle { file_id, comment },
                    );
                } else {
                    self.toast_info("No comment thread selected");
                }
                return;
            }
            KeyCode::Char('X') => {
                if in_comments && self.focused_ai_thread_id.is_some() {
                    self.delete_focused_ai_thread();
                    return;
                }
                self.trigger_delete_own_comment_or_reply();
                return;
            }
            KeyCode::Char('/') => {
                self.page_search_active = true;
                self.page_search_input.clear();
                self.page_search_input.set_mode(ViMode::Insert);
                return;
            }
            _ => {}
        }

        // 8. Comments sidebar focus keys (full Wave 2 parity!)
        if in_comments {
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_sidebar.scroll_by(1);
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_sidebar.scroll_by(-1);
                    }
                }
                KeyCode::Char('d') if !ctrl => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_sidebar.scroll_by(10);
                    }
                }
                KeyCode::Char('u') if !ctrl => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_sidebar.scroll_by(-10);
                    }
                }
                KeyCode::Char('f') if ctrl => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let step = ((sheet.comments_sidebar.view_height as f32) * 0.8)
                            .round()
                            .max(1.0) as isize;
                        sheet.comments_sidebar.scroll_by(step);
                    }
                }
                KeyCode::Char('b') if ctrl => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let step = ((sheet.comments_sidebar.view_height as f32) * 0.8)
                            .round()
                            .max(1.0) as isize;
                        sheet.comments_sidebar.scroll_by(-step);
                    }
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let step = ((sheet.comments_sidebar.view_height as f32) * 0.8)
                            .round()
                            .max(1.0) as isize;
                        sheet.comments_sidebar.scroll_by(step);
                    }
                }
                KeyCode::PageUp => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let step = ((sheet.comments_sidebar.view_height as f32) * 0.8)
                            .round()
                            .max(1.0) as isize;
                        sheet.comments_sidebar.scroll_by(-step);
                    }
                }
                KeyCode::Char('g') => self.pending_g_chord = true,
                KeyCode::Home => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_sidebar.scroll = 0;
                    }
                }
                KeyCode::Char('G') | KeyCode::End => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let max_s = sheet
                            .comments_sidebar
                            .total_lines
                            .saturating_sub(sheet.comments_sidebar.view_height);
                        sheet.comments_sidebar.scroll = max_s;
                    }
                }
                KeyCode::Char('H') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet
                            .comments_sidebar
                            .scroll_to_thread(sheet.comment_cursor);
                    }
                }
                KeyCode::Char('L') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(&(_, end)) = sheet
                            .comments_sidebar
                            .thread_line_ranges
                            .get(sheet.comment_cursor)
                        {
                            sheet.comments_sidebar.scroll =
                                end.saturating_sub(sheet.comments_sidebar.view_height).min(
                                    sheet
                                        .comments_sidebar
                                        .total_lines
                                        .saturating_sub(sheet.comments_sidebar.view_height),
                                );
                        }
                    }
                }
                KeyCode::Char('n') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(c) = sheet.selected_comment().cloned() {
                            sheet.comments_sidebar.step_message(&c, true);
                        }
                    }
                }
                KeyCode::Char('p') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(c) = sheet.selected_comment().cloned() {
                            sheet.comments_sidebar.step_message(&c, false);
                        }
                    }
                }
                KeyCode::Char('e') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(c) = sheet.selected_comment().cloned() {
                            sheet.comments_sidebar.toggle_expand_focused_msg(&c);
                        }
                    }
                }
                KeyCode::Char('E') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(c) = sheet.selected_comment().cloned() {
                            sheet.comments_sidebar.toggle_expand_all_msgs(&c);
                        }
                    }
                }
                KeyCode::Char('t') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(dc) =
                            sheet.displayed_comments.get(sheet.comment_cursor).cloned()
                        {
                            sheet.comments_sidebar.toggle_thread_fold(&dc, true);
                        }
                    }
                }
                KeyCode::Char('T') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let items = sheet.displayed_comments.clone();
                        sheet.comments_sidebar.toggle_all_folds(&items);
                    }
                }
                KeyCode::Char('i') => {
                    self.trigger_edit_own_comment_or_reply();
                }
                KeyCode::Enter => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.sync_cursor_to_comment(me.as_ref());
                        sheet.pane_mode = SheetPaneMode::GridSplit;
                    }
                    self.maybe_load_active_sheet_chunk();
                }
                KeyCode::Char('[') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_width_pct =
                            sheet.comments_width_pct.saturating_sub(4).max(20);
                    }
                }
                KeyCode::Char(']') => {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.comments_width_pct = (sheet.comments_width_pct + 4).min(55);
                    }
                }
                _ => {}
            }
            return;
        }

        // 9. Grid focus keys!
        match key.code {
            // Mode toggle (`M`: Viewing <-> Editing)
            KeyCode::Char('M') => {
                let mut flush_now = false;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.editing {
                        sheet.editing = false;
                        if !sheet.pending_batch.is_empty() && sheet.failed_batch.is_none() {
                            flush_now = true;
                        }
                        self.toast_info("Switched to Viewing mode");
                    } else if !sheet.can_edit() && !self.offline {
                        self.toast_warning("Read-only spreadsheet — cannot enter Editing mode");
                    } else {
                        sheet.editing = true;
                        self.toast_info(
                            "Entered Editing mode (C-↵ save · M Viewing · C-q discard)",
                        );
                    }
                }
                if flush_now {
                    self.spawn_flush_active_sheet();
                }
            }
            // Merge-aware movement skipping hidden rows/cols, with count prefix
            KeyCode::Char('j') | KeyCode::Down => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.move_cursor(1, 0);
                    }
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('k') if editing && ctrl => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let (r, c) = sheet
                        .workbook
                        .active()
                        .map(|g| g.anchor_of(sheet.cursor_row, sheet.cursor_col))
                        .unwrap_or((sheet.cursor_row, sheet.cursor_col));
                    let (txt, url) = sheet
                        .workbook
                        .active()
                        .and_then(|g| g.cell(r, c))
                        .map(|cell| {
                            (
                                cell.display_value(),
                                cell.primary_url().unwrap_or_default().to_string(),
                            )
                        })
                        .unwrap_or_default();
                    self.hyperlink_target_is_sheet = true;
                    self.hyperlink_modal.open_for(&txt, &url, r, c, r, c);
                }
            }
            KeyCode::Char('i') if editing && ctrl => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.apply_selection_format(SheetFormatAction::ToggleItalic);
                }
                self.toast_info("Toggled italic");
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.move_cursor(-1, 0);
                    }
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.move_cursor(0, -1);
                    }
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.move_cursor(0, 1);
                    }
                }
            }
            // Excel-style block jumps (`w`/`b`/`{`/`}`)
            KeyCode::Char('w') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.block_jump(0, 1);
                    }
                }
            }
            KeyCode::Char('b') if !ctrl && !editing => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.block_jump(0, -1);
                    }
                }
            }
            KeyCode::Char('{') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.block_jump(-1, 0);
                    }
                }
            }
            KeyCode::Char('}') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    for _ in 0..count {
                        sheet.block_jump(1, 0);
                    }
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('0') | KeyCode::Home => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.cursor_col = 0;
                }
            }
            KeyCode::Char('^') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if let Some(grid) = sheet.workbook.active() {
                        if let Some(first) = grid
                            .rows
                            .get(sheet.cursor_row)
                            .and_then(|row| row.iter().position(|c| !c.is_empty()))
                        {
                            sheet.cursor_col = first;
                        } else {
                            sheet.cursor_col = 0;
                        }
                    }
                }
            }
            KeyCode::Char('$') | KeyCode::End => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if let Some(grid) = sheet.workbook.active() {
                        let last_nonempty = grid
                            .rows
                            .get(sheet.cursor_row)
                            .and_then(|row| row.iter().rposition(|c| !c.is_empty()))
                            .unwrap_or_else(|| grid.last_populated_col());
                        sheet.cursor_col = last_nonempty;
                    }
                }
            }
            // Viewport-scaled half-page & full-page scrolling
            KeyCode::Char('d') if ctrl || !editing => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let step = (sheet.view_rows / 2).max(4) * count;
                    sheet.move_cursor(step as isize, 0);
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('u') if ctrl || !editing => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let step = (sheet.view_rows / 2).max(4) * count;
                    sheet.move_cursor(-(step as isize), 0);
                }
            }
            KeyCode::Char('f') if ctrl => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let step = ((sheet.view_rows as f32) * 0.8).round().max(4.0) as isize;
                    sheet.move_cursor(step * (count as isize), 0);
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('b') if ctrl => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let step = ((sheet.view_rows as f32) * 0.8).round().max(4.0) as isize;
                    sheet.move_cursor(-step * (count as isize), 0);
                }
            }
            KeyCode::PageDown => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let step = ((sheet.view_rows as f32) * 0.8).round().max(4.0) as isize;
                    sheet.move_cursor(step * (count as isize), 0);
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::PageUp => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let step = ((sheet.view_rows as f32) * 0.8).round().max(4.0) as isize;
                    sheet.move_cursor(-step * (count as isize), 0);
                }
            }
            KeyCode::Char('g') => self.pending_g_chord = true,
            KeyCode::Char('G') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if let Some(grid) = sheet.workbook.active() {
                        let target = if let Some(n) = explicit_count {
                            n.saturating_sub(1).min(grid.total_rows.saturating_sub(1))
                        } else {
                            grid.last_populated_row()
                        };
                        sheet.cursor_row = target;
                    }
                }
                self.maybe_load_active_sheet_chunk();
            }
            // `:` Go-To prompt bar
            KeyCode::Char(':') => {
                self.sheet_goto_active = true;
                self.sheet_goto_input.clear();
                self.sheet_goto_input.set_mode(ViMode::Insert);
            }
            // Visual selection
            KeyCode::Char('v') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.visual_anchor.is_some() {
                        sheet.visual_anchor = None;
                    } else {
                        sheet.visual_anchor = Some((sheet.cursor_row, sheet.cursor_col));
                    }
                }
            }
            // Display toggles: `W` wrap, `|` wrapped-row dividers, `=` raw formulas
            KeyCode::Char('W') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.wrap_cells = !sheet.wrap_cells;
                    let wrapped = sheet.wrap_cells;
                    self.toast_info(if wrapped {
                        "Multi-line row wrap enabled (up to 4 lines/row)"
                    } else {
                        "Row wrap disabled (horizontal overflow active)"
                    });
                }
            }
            KeyCode::Char('|') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.show_row_dividers = !sheet.show_row_dividers;
                    let on = sheet.show_row_dividers;
                    self.toast_info(if on {
                        "Wrapped row dividers shown"
                    } else {
                        "Wrapped row dividers hidden"
                    });
                }
            }
            KeyCode::Char('=') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.show_formulas = !sheet.show_formulas;
                    let on = sheet.show_formulas;
                    self.toast_info(if on {
                        "Showing raw formulas in grid"
                    } else {
                        "Showing evaluated values in grid"
                    });
                }
            }
            // Column width manual overrides (`[` narrows / `]` widens ±4 from actual displayed width)
            KeyCode::Char('[') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let c = sheet.cursor_col;
                    let base_w = sheet.last_col_widths.get(c).copied().unwrap_or(16);
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let cur = grid.col_width_overrides.get(&c).copied().unwrap_or(base_w);
                        let next = cur.saturating_sub(4).max(6);
                        grid.col_width_overrides.insert(c, next);
                    }
                }
            }
            KeyCode::Char(']') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let c = sheet.cursor_col;
                    let base_w = sheet.last_col_widths.get(c).copied().unwrap_or(16);
                    if let Some(grid) = sheet.workbook.active_mut() {
                        let cur = grid.col_width_overrides.get(&c).copied().unwrap_or(base_w);
                        let next = (cur + 4).min(80);
                        grid.col_width_overrides.insert(c, next);
                    }
                }
            }
            // Worksheet tab switching (`<` / `>`) and searchable Tabs modal (`o`)
            KeyCode::Char('<') => {
                if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                {
                    self.spawn_flush_active_sheet();
                }
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let n = sheet.workbook.sheets.len();
                    if n > 1 {
                        let prev = (sheet.workbook.active_sheet + n - 1) % n;
                        sheet.switch_sheet(prev, me.as_ref());
                    }
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('>') => {
                if matches!(&self.active_view, ActiveView::Sheet(s) if !s.pending_batch.is_empty() && s.failed_batch.is_none())
                {
                    self.spawn_flush_active_sheet();
                }
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let n = sheet.workbook.sheets.len();
                    if n > 1 {
                        let next = (sheet.workbook.active_sheet + 1) % n;
                        sheet.switch_sheet(next, me.as_ref());
                    }
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('o') => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let entries: Vec<SheetTabEntry> = sheet
                        .workbook
                        .sheets
                        .iter()
                        .enumerate()
                        .map(|(idx, g)| SheetTabEntry {
                            idx,
                            sheet_id: g.sheet_id,
                            title: g.title.clone(),
                            cols: g.total_cols,
                            rows: g.total_rows,
                            hidden: g.hidden,
                        })
                        .collect();
                    self.sheet_tabs_modal
                        .open_with(entries, sheet.workbook.active_sheet);
                }
            }
            // Refresh active sheet from API (`R`) — guard failed_batch & flush pending edits first!
            KeyCode::Char('R') => {
                if self.offline {
                    self.toast_warning("Offline mode — cannot refresh from Google Sheets");
                } else {
                    let refresh_state = if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if sheet.failed_batch.is_some() {
                            Some(Err(
                                "Unsaved failed edits — press C-↵ to retry or C-q to discard before refreshing",
                            ))
                        } else if !sheet.pending_batch.is_empty() {
                            sheet.pending_batch.structural_reload = true;
                            Some(Ok(None))
                        } else {
                            Some(Ok(Some((
                                sheet.file.clone(),
                                sheet.workbook.active().map(|g| g.sheet_id),
                            ))))
                        }
                    } else {
                        None
                    };
                    match refresh_state {
                        Some(Err(msg)) => self.toast_warning(msg),
                        Some(Ok(None)) => {
                            self.toast_info("Flushing pending edits before refresh...");
                            self.spawn_flush_active_sheet();
                        }
                        Some(Ok(Some((file, gid)))) => {
                            self.toast_info("Refreshing spreadsheet...");
                            self.spawn_fetch_sheet(file, gid);
                        }
                        None => {}
                    }
                }
            }
            // Search navigation (`n`, and `N` in Viewing mode when search matches exist;
            // otherwise `N` in Viewing opens Cell Note modal read-only or editable!)
            KeyCode::Char('n') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.next_search_match(true);
                }
                self.maybe_load_active_sheet_chunk();
            }
            KeyCode::Char('N') if !editing => {
                let has_matches = matches!(
                    &self.active_view,
                    ActiveView::Sheet(s) if !s.search_matches.is_empty()
                );
                if has_matches {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.next_search_match(false);
                    }
                    self.maybe_load_active_sheet_chunk();
                } else if let ActiveView::Sheet(sheet) = &self.active_view {
                    let (r, c) = sheet
                        .workbook
                        .active()
                        .map(|g| g.anchor_of(sheet.cursor_row, sheet.cursor_col))
                        .unwrap_or((sheet.cursor_row, sheet.cursor_col));
                    let existing = sheet
                        .workbook
                        .active()
                        .and_then(|g| g.cell(r, c))
                        .and_then(|cd| cd.note.as_deref())
                        .unwrap_or("");
                    let read_only = !sheet.can_edit() && !self.offline;
                    self.cell_note_modal
                        .open_for(r, c, format_cell_a1(r, c), existing, read_only);
                }
            }
            // Links (`O`), Browser (`B`), Yank (`y`), Deep-link (`Y`), Snooze (`z`), Share (`p` in Viewing)
            KeyCode::Char('O') => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let links = sheet.all_links_prioritized();
                    self.link_picker.open_from_sources("", &links);
                    if self.link_picker.links.is_empty() {
                        self.link_picker.close();
                        self.toast_info("No links found in this worksheet");
                    }
                }
            }
            KeyCode::Char('B') if !editing => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let url = sheet.active_cell_deep_link();
                    self.open_in_browser(&url);
                }
            }
            KeyCode::Char('y') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let tsv = sheet.yank_selection();
                    let _ = copy_to_clipboard(&tsv);
                    self.toast_success("Yanked TSV (formulas ready for A1-shifted `p`)");
                }
            }
            KeyCode::Char('Y') => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let url = sheet.active_cell_deep_link();
                    let _ = copy_to_clipboard(&url);
                    self.toast_success("Copied cell deep link (&range=...) to clipboard");
                }
            }
            KeyCode::Char('z') if !editing => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let file = sheet.file.clone();
                    self.trigger_snooze_for_files(vec![file]);
                }
            }
            KeyCode::Char('p') if !editing => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let file = sheet.file.clone();
                    self.open_sharing_modal(file);
                }
            }
            // External `$EDITOR`/Neovim TSV bulk edit (`I` in Viewing mode!)
            KeyCode::Char('I') if !editing => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    if !sheet.can_edit() && !self.offline {
                        self.toast_warning("Read-only spreadsheet — cannot edit in editor");
                    } else {
                        self.pending_external_sheet_editor = Some(PendingExternalSheetEditor {
                            file_id: sheet.file.id.clone(),
                            sheet_idx: sheet.workbook.active_sheet,
                            cursor_row: sheet.cursor_row,
                            cursor_col: sheet.cursor_col,
                        });
                    }
                }
            }
            // Cell-anchored Floating Editor triggers & Checkbox/Dropdown interactive widgets
            KeyCode::Enter => self.open_sheet_cell_editor(false, false, true),
            KeyCode::Char(' ') => {
                let is_cb = matches!(
                    &self.active_view,
                    ActiveView::Sheet(s) if (s.can_edit() || self.offline) && s.workbook.active().and_then(|g| {
                        let (ar, ac) = g.anchor_of(s.cursor_row, s.cursor_col);
                        g.cell(ar, ac)
                    }).is_some_and(|c| c.is_checkbox())
                );
                if is_cb {
                    self.open_sheet_cell_editor(false, false, true);
                }
            }
            KeyCode::Char('i') | KeyCode::Char('a') | KeyCode::Char('A') | KeyCode::F(2) => {
                self.open_sheet_cell_editor(false, false, false);
            }
            KeyCode::Char('I') if editing => {
                self.open_sheet_cell_editor(true, false, false);
            }
            KeyCode::Char('s') => {
                self.open_sheet_cell_editor(false, true, false);
            }
            // Formatting (`b`/`B` menu; `Ctrl+i` quick italic and `Ctrl+k` 2-field Hyperlink handled above)
            KeyCode::Char('b') | KeyCode::Char('B') if editing && !ctrl => {
                self.sheet_format_modal.open_menu();
            }
            // Unified Table Menu (`t`: rows/cols/merge/sort/freeze)
            KeyCode::Char('t') if editing => {
                self.sheet_table_modal.open_menu();
            }
            // Multi-line Cell Note Modal (`N` in Editing)
            KeyCode::Char('N') if editing => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let (r, c) = sheet
                        .workbook
                        .active()
                        .map(|g| g.anchor_of(sheet.cursor_row, sheet.cursor_col))
                        .unwrap_or((sheet.cursor_row, sheet.cursor_col));
                    let existing = sheet
                        .workbook
                        .active()
                        .and_then(|g| g.cell(r, c))
                        .and_then(|cd| cd.note.as_deref())
                        .unwrap_or("");
                    self.cell_note_modal
                        .open_for(r, c, format_cell_a1(r, c), existing, false);
                }
            }
            // Paste (`p`/`P` in Editing), Cut (`d` in Editing), Clear (`x`/`Delete` in Editing), Undo/Redo (`u`/`Ctrl+r` in Editing)
            KeyCode::Char('p') | KeyCode::Char('P') if editing => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.clipboard.cells.is_empty() {
                        self.toast_info("Nothing yanked yet (`y` to yank cells)");
                    } else {
                        let edits = sheet.clipboard.paste_at(sheet.cursor_row, sheet.cursor_col);
                        let n = edits.len();
                        sheet.apply_cell_edits(edits);
                        self.toast_success(format!("Pasted {n} cell(s) with A1 formula shifting"));
                    }
                }
            }
            KeyCode::Char('d') if editing && !ctrl => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let (r1, c1, r2, c2) = sheet.selection_bounds();
                    let tsv = sheet.yank_selection();
                    let _ = copy_to_clipboard(&tsv);
                    let mut clears = Vec::new();
                    for r in r1..=r2 {
                        for c in c1..=c2 {
                            clears.push((r, c, String::new()));
                        }
                    }
                    sheet.apply_cell_edits(clears);
                    self.toast_info("Cut selected cell(s)");
                }
            }
            KeyCode::Char('x') | KeyCode::Delete if editing => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let (r1, c1, r2, c2) = sheet.selection_bounds();
                    let mut clears = Vec::new();
                    for r in r1..=r2 {
                        for c in c1..=c2 {
                            clears.push((r, c, String::new()));
                        }
                    }
                    sheet.visual_anchor = None;
                    sheet.apply_cell_edits(clears);
                    self.toast_info("Cleared selected cell(s)");
                }
            }
            KeyCode::Char('u') if editing && !ctrl => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.undo() {
                        self.toast_info("Undo");
                    } else {
                        self.toast_info("Nothing to undo");
                    }
                }
            }
            KeyCode::Char('r') if editing && ctrl => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.redo() {
                        self.toast_info("Redo");
                    } else {
                        self.toast_info("Nothing to redo");
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_dashboard_key(&mut self, key: KeyEvent) -> Option<AppExit> {
        if self.search_active {
            // Single Esc cancels search bar cleanly even in Insert mode.
            if key.code == KeyCode::Esc {
                self.search_active = false;
                self.search_input.clear();
                self.rebuild_dashboard_rows();
                return None;
            }
            if key.code == KeyCode::Enter {
                let q = self.search_input.text().trim().to_string();
                self.search_active = false;
                if let Some(target) = detect_pasted_workspace_target(&q) {
                    self.search_input.clear();
                    self.active_search_query = None;
                    self.toast_info(format!("Opening `{}`...", target.file_id));
                    self.open_launch_target(target);
                    return None;
                }
                self.active_search_query = if q.is_empty() { None } else { Some(q) };
                self.rebuild_dashboard_rows();
                self.refresh_active_list();
                return None;
            }
            match self.search_input.handle_key(key) {
                ViAction::Submit => {
                    let q = self.search_input.text().trim().to_string();
                    self.search_active = false;
                    if let Some(target) = detect_pasted_workspace_target(&q) {
                        self.search_input.clear();
                        self.active_search_query = None;
                        self.toast_info(format!("Opening `{}`...", target.file_id));
                        self.open_launch_target(target);
                        return None;
                    }
                    self.active_search_query = if q.is_empty() { None } else { Some(q) };
                    self.rebuild_dashboard_rows();
                    self.refresh_active_list();
                }
                ViAction::Escape => {
                    self.search_active = false;
                    self.search_input.clear();
                    self.rebuild_dashboard_rows();
                }
                _ => {
                    // Live incremental local filtering as you type
                    self.rebuild_dashboard_rows();
                }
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

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                if !self.marked_ids.is_empty() {
                    self.marked_ids.clear();
                    self.toast_info("Cleared marked files");
                } else if self.active_search_query.take().is_some() {
                    self.search_input.clear();
                    self.rebuild_dashboard_rows();
                    self.refresh_active_list();
                } else {
                    self.exit_modal.open();
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_cursor(-1),
            KeyCode::Char('J') => self.jump_section(true),
            KeyCode::Char('K') => self.jump_section(false),
            KeyCode::Char('d') if ctrl || key.modifiers.is_empty() => {
                self.move_cursor(10);
            }
            KeyCode::Char('u') if ctrl || key.modifiers.is_empty() => {
                self.move_cursor(-10);
            }
            KeyCode::PageDown => self.move_cursor(15),
            KeyCode::PageUp => self.move_cursor(-15),
            KeyCode::Home => self.move_cursor_top(),
            KeyCode::End => self.move_cursor_bottom(),
            KeyCode::Char('g') => self.pending_g_chord = true,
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
                if let Some(q) = &self.active_search_query {
                    self.search_input.set_text(q);
                } else {
                    self.search_input.clear();
                }
                self.search_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('R') | KeyCode::Char('r') => {
                self.hydrated_comment_ids.clear();
                self.refresh_active_list();
            }
            KeyCode::Char('*') | KeyCode::Char('s') => self.toggle_star_targets(),
            KeyCode::Char('m') => self.toggle_read_unread_targets(),
            KeyCode::Char('x') if ctrl => {
                let visible_ids: Vec<String> = self
                    .rows
                    .iter()
                    .filter_map(|r| r.file().map(|f| f.id.clone()))
                    .collect();
                let all_marked = !visible_ids.is_empty()
                    && visible_ids.iter().all(|id| self.marked_ids.contains(id));
                if all_marked {
                    for id in visible_ids {
                        self.marked_ids.remove(&id);
                    }
                    self.toast_info("Cleared marks");
                } else {
                    let count = visible_ids.len();
                    for id in visible_ids {
                        self.marked_ids.insert(id);
                    }
                    self.toast_info(format!("Marked {count} visible files"));
                }
            }
            KeyCode::Char('x') => {
                if let Some(file) = self.selected_file() {
                    let id = file.id.clone();
                    if !self.marked_ids.remove(&id) {
                        self.marked_ids.insert(id);
                    }
                    self.move_cursor(1);
                }
            }
            KeyCode::Char('X') => {
                if !self.marked_ids.is_empty() {
                    self.marked_ids.clear();
                    self.toast_info("Cleared all marks");
                }
            }
            KeyCode::Char('z') => {
                let targets = self.dashboard_target_files();
                if !targets.is_empty() {
                    self.trigger_snooze_for_files(targets);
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
            KeyCode::Char('p') => {
                if let Some(file) = self.selected_file().cloned() {
                    self.open_sharing_modal(file);
                }
            }
            KeyCode::Enter if is_submit_key(key) => {
                if let Some(file) = self.selected_file().cloned() {
                    self.single_file_mode = true;
                    self.open_file(file, None);
                }
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                if let Some(file) = self.selected_file().cloned() {
                    // Mark file viewed/read when popping out to a new kmux tab
                    let me = self.current_user().cloned();
                    let comments_copy = self.cache.get_comments(&file.id).map(|c| c.to_vec());
                    self.state.record_opened(&file.id);
                    self.state.mark_read(
                        &file.id,
                        comments_copy.as_deref(),
                        me.as_ref(),
                        Utc::now(),
                    );
                    let _ = self.state.save(&self.paths.state_file);
                    self.rebuild_dashboard_rows();
                    self.open_file_in_new_tab(file);
                }
            }
            KeyCode::Enter => {
                if let Some(group) = self
                    .rows
                    .get(self.cursor)
                    .and_then(DashboardRow::collapsible_group)
                {
                    match group {
                        TriageGroup::Recent => {
                            self.state.collapsed_recent = !self.state.collapsed_recent;
                        }
                        TriageGroup::Snoozed => {
                            self.state.collapsed_snoozed = !self.state.collapsed_snoozed;
                        }
                        TriageGroup::NeedsAttention => {}
                    }
                    let _ = self.state.save(&self.paths.state_file);
                    self.rebuild_dashboard_rows();
                } else if let Some(file) = self.selected_file().cloned() {
                    self.open_file(file, None);
                }
            }
            KeyCode::Char('O') => {
                if let Some(file) = self.selected_file().cloned() {
                    let links = self.dashboard_links_for_file(&file);
                    if links.is_empty() {
                        self.toast_info("No links found for selected file");
                    } else {
                        self.link_picker.open_with_links(links);
                    }
                }
            }
            KeyCode::Char('q') => {
                if let Some(file) = self.selected_file().cloned() {
                    self.open_dashboard_agy_modal(&file, false);
                }
            }
            KeyCode::Char('Q') => {
                if let Some(file) = self.selected_file().cloned() {
                    self.open_dashboard_agy_modal(&file, true);
                }
            }
            KeyCode::Char('I') => {
                if self.offline {
                    self.toast_warning("Offline mode — external editor sync disabled");
                } else if let Some(file) = self.selected_file().cloned() {
                    if file.kind == FileKind::Doc {
                        self.pending_external_after_load = Some(file.id.clone());
                        self.open_file(file, None);
                    } else {
                        self.toast_info("External Markdown editor is for Google Docs");
                    }
                }
            }
            KeyCode::Char('B') => {
                if let Some(file) = self.selected_file().cloned() {
                    self.open_in_browser(&file.web_url());
                }
            }
            KeyCode::Char('y') => {
                if let Some(file) = self.selected_file() {
                    let _ = copy_to_clipboard(&file.web_url());
                    self.toast_success("Copied link to clipboard (OSC 52)");
                }
            }
            KeyCode::Char('Y') => {
                if let Some(file) = self.selected_file() {
                    let md = format!("[{}]({})", file.name, file.web_url());
                    let _ = copy_to_clipboard(&md);
                    self.toast_success("Copied Markdown link to clipboard (OSC 52)");
                }
            }
            KeyCode::Char('L') if !self.offline => {
                self.open_login_wizard();
            }
            _ => {}
        }
        None
    }

    fn dashboard_target_files(&self) -> Vec<DriveFile> {
        if !self.marked_ids.is_empty() {
            let mut out = Vec::new();
            for row in &self.rows {
                if let Some(f) = row.file() {
                    if self.marked_ids.contains(&f.id) {
                        out.push(f.clone());
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.selected_file().cloned().into_iter().collect()
    }

    fn trigger_snooze_for_files(&mut self, targets: Vec<DriveFile>) {
        if targets.is_empty() {
            return;
        }
        let now = Utc::now();
        let all_snoozed = targets.iter().all(|f| self.state.is_snoozed(&f.id, now));
        // Quick-unsnooze when pressing `z` on already-snoozed doc(s)
        if all_snoozed {
            let count = targets.len();
            for f in &targets {
                self.state.unsnooze(&f.id);
                self.marked_ids.remove(&f.id);
            }
            let _ = self.state.save(&self.paths.state_file);
            self.rebuild_dashboard_rows();
            if count == 1 {
                self.toast_success(format!("Unsnoozed \"{}\"", targets[0].name));
            } else {
                self.toast_success(format!("Unsnoozed {count} files"));
            }
            return;
        }

        let label = if targets.len() == 1 {
            targets[0].name.clone()
        } else {
            format!("{} marked files", targets.len())
        };
        let any_snoozed = targets.iter().any(|f| self.state.is_snoozed(&f.id, now));
        self.snooze_target_ids = targets.into_iter().map(|f| f.id).collect();
        self.snooze_modal.open_for(label, any_snoozed);
    }

    fn toggle_read_unread_targets(&mut self) {
        let targets = self.dashboard_target_files();
        if targets.is_empty() {
            return;
        }
        let now = Utc::now();
        let me = self.current_user().cloned();
        let any_unread = targets.iter().any(|f| {
            let comments = self.cache.get_comments(&f.id);
            compute_file_attention(f, comments, &self.state, me.as_ref(), now).is_unread()
        });

        let count = targets.len();
        for f in &targets {
            if any_unread {
                let comments_copy = self.cache.get_comments(&f.id).map(|c| c.to_vec());
                self.state
                    .mark_read(&f.id, comments_copy.as_deref(), me.as_ref(), now);
            } else {
                self.state.mark_unread(&f.id);
            }
            self.marked_ids.remove(&f.id);
        }
        let _ = self.state.save(&self.paths.state_file);
        self.rebuild_dashboard_rows();
        let verb = if any_unread {
            "Marked read"
        } else {
            "Marked unread"
        };
        if count == 1 {
            self.toast_info(format!("{verb}: \"{}\"", targets[0].name));
        } else {
            self.toast_info(format!("{verb} ({count} files)"));
        }
    }

    fn switch_tab(&mut self, tab: DashboardTab) {
        self.active_search_query = None;
        self.search_input.clear();
        self.marked_ids.clear();
        self.state.active_tab = tab;
        let _ = self.state.save(&self.paths.state_file);
        self.rebuild_dashboard_rows();
        self.refresh_active_list();
    }

    fn toggle_star_targets(&mut self) {
        if self.offline {
            self.toast_warning("Cannot update star in offline mode");
            return;
        }
        let targets = self.dashboard_target_files();
        if targets.is_empty() {
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        // If any target is unstarred, star all; otherwise unstar all.
        let new_starred = targets.iter().any(|f| !f.starred);
        for file in &targets {
            let prev_starred = file.starred;
            let mut optimistic = file.clone();
            optimistic.starred = new_starred;
            self.cache.upsert_file(optimistic);
            self.marked_ids.remove(&file.id);

            let clients = clients.clone();
            let tx = self.bg_tx.clone();
            let fid = file.id.clone();
            self.in_flight += 1;
            tokio::spawn(async move {
                match clients.drive.set_starred(&fid, new_starred).await {
                    Ok(updated) => {
                        let _ = tx.send(BgEvent::FileUpdated(updated));
                    }
                    Err(err) => {
                        let _ = tx.send(BgEvent::StarUpdateFailed {
                            file_id: fid,
                            revert_starred: prev_starred,
                            error: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        self.rebuild_dashboard_rows();
    }

    fn spawn_create_file(&mut self, title: String, kind: FileKind, initial_markdown: String) {
        let Some(clients) = self.clients.clone() else {
            self.toast_warning("Sign in first (`L`) to create files");
            return;
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients.drive.create_file(&title, kind).await {
                Ok(file) => {
                    let mut warning = None;
                    if kind == FileKind::Doc && !initial_markdown.trim().is_empty() {
                        let reqs = markdown_to_initial_doc_requests(&initial_markdown);
                        if !reqs.is_empty() {
                            if let Err(err) = clients.docs.batch_update(&file.id, None, reqs).await
                            {
                                warning = Some(format!(
                                    "Created \"{}\", but initial Markdown failed: {err}",
                                    file.name
                                ));
                            }
                        }
                    }
                    let _ = tx.send(BgEvent::FileCreated { file, warning });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Create failed: {err:#}")));
                }
            }
        });
    }

    fn open_file_in_new_tab(&mut self, file: DriveFile) -> bool {
        if !is_kmux_managed() {
            self.open_file(file, None);
            return false;
        }
        let flag = match file.kind {
            FileKind::Doc => "--doc",
            FileKind::Sheet => "--sheet",
        };
        let mut args = vec![flag.to_string(), file.id.clone()];
        if let Some(acct) = &self.paths.account {
            args.push("--account".to_string());
            args.push(acct.clone());
        }
        if self.offline {
            args.push("--offline".to_string());
        }
        let self_bin = std::env::current_exe()
            .map(|p| dash_ui::terminal::resolve_restart_exe_path(&p))
            .unwrap_or_else(|_| PathBuf::from("gdocs-dash"));
        let kmux_bin = dirs::home_dir()
            .map(|h| h.join(".local/bin/kmux"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("kmux"));
        let tab_title: String = file.name.chars().take(28).collect();
        let status = std::process::Command::new(&kmux_bin)
            .args([
                "new-tab",
                "--location",
                "after",
                "--title",
                &tab_title,
                "--",
            ])
            .arg(&self_bin)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match status {
            Ok(st) if st.success() => {
                self.toast_success(format!("Opened \"{}\" in new kmux tab", file.name));
                true
            }
            _ => {
                self.toast_warning("Could not spawn kmux tab — staying in current pane");
                false
            }
        }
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
            LoginModalAction::None | LoginModalAction::CopyAuthUrl(_) => {}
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
                Err(err) => self.login_modal.error = Some(format!("{err:#}")),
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
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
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
                    Err(err) => self.login_modal.error = Some(format!("{err:#}")),
                }
            }
            LoginModalAction::BackToCredentials => {
                if let Some(cancel) = self.login_cancel_tx.take() {
                    let _ = cancel.send(());
                }
            }
            LoginModalAction::RestartSession => self.start_oauth_session(),
            LoginModalAction::SubmitRedirect(url) => {
                if let Some(tx) = self.login_manual_tx.take() {
                    let _ = tx.send(url);
                }
            }
            LoginModalAction::OpenAuthUrl(url) => self.open_in_browser(&url),
        }
    }

    fn draw(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
        self.hyperlinks.clear();
        self.update_footer();

        let theme_mode = self.theme_watcher.mode();
        let me = self.current_user().cloned();
        let cell_px = query_terminal_cell_size();
        let mut desired_cursor: Option<(u16, u16)> = None;
        let mut visible_doc_images: Vec<VisibleInlineImage> = Vec::new();
        let mut zoom_payload: Option<ZoomRenderPayload> = None;

        let term_size = terminal.size()?;
        self.last_term_width = term_size.width;
        let chrome_rows = if self.search_active { 8 } else { 5 };
        let list_height = term_size.height.saturating_sub(chrome_rows) as usize;
        if list_height > 0 {
            if self.cursor < self.scroll {
                self.scroll = self.cursor;
            } else if self.cursor >= self.scroll + list_height {
                self.scroll = self.cursor + 1 - list_height;
            }
        }

        let now = Utc::now();
        let tab_counts = self.compute_all_tab_counts(now);
        let highlight_query = self.active_live_filter();
        let syncing = self.in_flight > 0;
        let spinner_tick = self.footer.spinner_tick;
        // Solid cursor for 700ms after any cursor movement, then gentle 560ms blink
        let blink_on = self.last_cursor_move.elapsed() < Duration::from_millis(700)
            || (self.blink_ticks / 7).is_multiple_of(2);
        let filter_counts_and_cfg = match &self.active_view {
            ActiveView::Doc(doc) => Some((doc.comment_cfg, doc.compute_filter_counts(me.as_ref()))),
            ActiveView::Sheet(sheet) => {
                Some((sheet.comment_cfg, sheet.compute_filter_counts(me.as_ref())))
            }
            _ => None,
        };

        let completed = terminal.draw(|frame| {
            let full = frame.area();
            let buf = frame.buffer_mut();

            let bottom_prompt_h = if self.page_search_active || self.sheet_goto_active {
                3
            } else {
                0
            };
            let layout = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(1),
                    Constraint::Length(bottom_prompt_h),
                    Constraint::Length(2),
                ])
                .split(full);

            match &mut self.active_view {
                ActiveView::Dashboard => {
                    let selected_comments: Vec<DriveComment> = self
                        .rows
                        .get(self.cursor)
                        .and_then(DashboardRow::file)
                        .and_then(|f| self.cache.get_comments(&f.id))
                        .map(|s| s.to_vec())
                        .unwrap_or_default();

                    let view = DashboardView {
                        active_tab: self.state.active_tab,
                        tab_counts,
                        type_filter: self.state.type_filter,
                        search_active: self.search_active,
                        active_search_query: self.active_search_query.as_deref(),
                        highlight_query: highlight_query.as_deref(),
                        rows: &self.rows,
                        cursor: self.cursor,
                        scroll: self.scroll,
                        marked_ids: &self.marked_ids,
                        selected_comments: &selected_comments,
                        user_email: self
                            .cache
                            .data
                            .about
                            .as_ref()
                            .map(|a| a.user.email_address.as_str())
                            .filter(|s| !s.is_empty()),
                        offline: self.offline,
                        syncing,
                        spinner_tick,
                        now,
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
                ActiveView::Doc(doc) => {
                    let inline_comp = if self.comment_modal.open
                        && self.comment_modal.supports_inline()
                        && full.width >= 60
                        && doc.pane_mode != DocPaneMode::DocFullWidth
                    {
                        Some(&mut self.comment_modal)
                    } else {
                        None
                    };
                    let ai_inline = if self.ai_composer.open
                        && full.width >= 60
                        && doc.pane_mode != DocPaneMode::DocFullWidth
                    {
                        Some(&mut self.ai_composer)
                    } else {
                        None
                    };
                    let doc_ai_threads = self
                        .state
                        .ai_threads
                        .get(&doc.file.id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let ai_sidebar = Some(AiSidebarContext {
                        threads: doc_ai_threads,
                        focused_thread_id: self.focused_ai_thread_id.as_deref(),
                        inline_composer: ai_inline,
                        spinner_tick,
                    });
                    let (imgs, ed_cur) = render_doc_page(
                        layout[0],
                        buf,
                        doc,
                        me.as_ref(),
                        &self.loaded_images,
                        cell_px,
                        blink_on,
                        spinner_tick,
                        now,
                        &mut self.hyperlinks,
                        inline_comp,
                        ai_sidebar,
                    );
                    visible_doc_images = imgs;
                    desired_cursor = ed_cur;
                }
                ActiveView::Sheet(sheet) => {
                    let inline_comp = if self.comment_modal.open
                        && self.comment_modal.supports_inline()
                        && full.width >= 76
                        && sheet.pane_mode != SheetPaneMode::GridFull
                    {
                        Some(&mut self.comment_modal)
                    } else {
                        None
                    };
                    let ai_inline = if self.ai_composer.open
                        && full.width >= 76
                        && sheet.pane_mode != SheetPaneMode::GridFull
                    {
                        Some(&mut self.ai_composer)
                    } else {
                        None
                    };
                    let sheet_ai_threads = self
                        .state
                        .ai_threads
                        .get(&sheet.file.id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let ai_sidebar = Some(AiSidebarContext {
                        threads: sheet_ai_threads,
                        focused_thread_id: self.focused_ai_thread_id.as_deref(),
                        inline_composer: ai_inline,
                        spinner_tick,
                    });
                    let inline_cur = render_sheet_page(
                        layout[0],
                        buf,
                        sheet,
                        spinner_tick,
                        theme_mode == ThemeMode::Light,
                        now,
                        &mut self.hyperlinks,
                        inline_comp,
                        ai_sidebar,
                    );
                    if sheet.cell_editor.open {
                        desired_cursor = sheet.cell_editor.render_anchored(
                            sheet.grid_screen_rect,
                            sheet.active_cell_screen_rect,
                            buf,
                        );
                    } else {
                        desired_cursor = inline_cur;
                    }
                }
            }

            if self.sheet_goto_active && layout[1].height >= 3 {
                let block = Block::default()
                    .title(" : Go To Cell / Range / Tab (↵: jump · Esc: cancel) ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme::focused_border_style())
                    .style(Style::default().bg(ratatui::style::Color::Reset));
                let inner = block.inner(layout[1]);
                block.render(layout[1], buf);
                desired_cursor = self.sheet_goto_input.render(inner, buf, true);
            } else if self.page_search_active && layout[1].height >= 3 {
                let block = Block::default()
                    .title(" Search (live filter · ↵: jump · Esc: cancel) ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme::focused_border_style())
                    .style(Style::default().bg(ratatui::style::Color::Reset));
                let inner = block.inner(layout[1]);
                block.render(layout[1], buf);
                desired_cursor = self.page_search_input.render(inner, buf, true);
            }

            // Footer
            DynamicFooter::new(&self.footer).render(layout[2], buf);

            let comment_rendered_inline = self.comment_modal.open
                && self.comment_modal.supports_inline()
                && match &self.active_view {
                    ActiveView::Doc(d) => {
                        full.width >= 60 && d.pane_mode != DocPaneMode::DocFullWidth
                    }
                    ActiveView::Sheet(s) => {
                        full.width >= 76 && s.pane_mode != SheetPaneMode::GridFull
                    }
                    ActiveView::Dashboard => false,
                };
            let ai_rendered_inline = self.ai_composer.open
                && match &self.active_view {
                    ActiveView::Doc(d) => {
                        full.width >= 60 && d.pane_mode != DocPaneMode::DocFullWidth
                    }
                    ActiveView::Sheet(s) => {
                        full.width >= 76 && s.pane_mode != SheetPaneMode::GridFull
                    }
                    ActiveView::Dashboard => false,
                };

            // Modals layered cleanly on top
            if self.create_modal.open {
                desired_cursor = self.create_modal.render(full, buf);
            }
            if self.snooze_modal.open {
                self.snooze_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.comment_filter_modal.open {
                if let Some((cfg, counts)) = filter_counts_and_cfg {
                    self.comment_filter_modal.render(full, buf, cfg, counts);
                }
                desired_cursor = None;
            }
            if self.post_picker_modal.open {
                self.post_picker_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.comment_modal.open && !comment_rendered_inline {
                desired_cursor = self.comment_modal.render(full, buf);
            }
            if self.ai_composer.open {
                if !ai_rendered_inline {
                    desired_cursor = self.ai_composer.render_centered(full, buf);
                }
                if self.ai_composer.model_picker_open {
                    self.ai_composer.render_model_picker_overlay(full, buf);
                    desired_cursor = None;
                }
            }
            if self.agy_modal.open {
                desired_cursor = self.agy_modal.render(full, buf);
            }
            if self.text_prompt.open {
                desired_cursor = self.text_prompt.render(full, buf);
            }
            if self.hyperlink_modal.open {
                desired_cursor = self.hyperlink_modal.render(full, buf);
            }
            if self.table_menu_modal.open {
                self.table_menu_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.insert_table_modal.open {
                self.insert_table_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.sheet_tabs_modal.open {
                self.sheet_tabs_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.dropdown_picker_modal.open {
                self.dropdown_picker_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.sheet_format_modal.open {
                self.sheet_format_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.sheet_table_modal.open {
                self.sheet_table_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.cell_note_modal.open {
                desired_cursor = self.cell_note_modal.render(full, buf);
            }
            if self.conflict_modal.open {
                self.conflict_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.api_error_modal.open {
                self.api_error_modal.render(full, buf, &mut self.hyperlinks);
                desired_cursor = None;
            }
            if self.sharing_modal.open {
                desired_cursor = self.sharing_modal.render(full, buf);
            }
            if self.image_zoom_modal.open {
                let loaded = self
                    .image_zoom_modal
                    .current_image()
                    .and_then(|img| self.loaded_images.get(&img.object_id));
                zoom_payload = self.image_zoom_modal.render(full, buf, loaded, cell_px);
                desired_cursor = None;
            }
            if self.link_picker.open {
                self.link_picker
                    .render_with_hyperlinks(full, buf, Some(&mut self.hyperlinks));
                desired_cursor = None;
            }
            if self.login_modal.open {
                desired_cursor = self.login_modal.render(full, buf, &mut self.hyperlinks);
            }
            if self.help_modal.open {
                self.help_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.confirm_modal.open {
                self.confirm_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.discard_modal.open {
                self.discard_modal.render(full, buf);
                desired_cursor = None;
            }
            if self.exit_modal.open {
                self.exit_modal.render(full, buf);
                desired_cursor = None;
            }

            if theme_mode == ThemeMode::Light {
                theme::remap_buffer_to_latte(buf);
            }
        })?;

        let mut stdout = io::stdout();
        let modal_insert = desired_cursor.is_some()
            && (matches!(
                &self.active_view,
                ActiveView::Sheet(s) if s.cell_editor.open
            ) || self.comment_modal.open
                || self.ai_composer.open
                || self.agy_modal.open
                || self.cell_note_modal.open
                || self.text_prompt.open
                || self.hyperlink_modal.open
                || self.create_modal.open
                || self.search_active
                || self.page_search_active
                || self.sheet_goto_active);
        let appearance = if modal_insert {
            CursorAppearance::ModalInsertBar
        } else if let ActiveView::Doc(d) = &self.active_view {
            if let Some(ed) = &d.editor {
                match ed.mode {
                    DocEditorMode::Insert => CursorAppearance::EditInsertGreen,
                    DocEditorMode::Normal => CursorAppearance::EditNormalPeach,
                    DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                        CursorAppearance::EditVisualBlue
                    }
                }
            } else {
                CursorAppearance::Default
            }
        } else {
            CursorAppearance::Default
        };
        if appearance != self.last_cursor_appearance {
            self.last_cursor_appearance = appearance;
            emit_cursor_appearance(&mut stdout, appearance);
        }
        let _ = emit_osc8_overlay_with_cursor(
            &mut stdout,
            completed.buffer,
            &self.hyperlinks,
            desired_cursor,
        );

        // Emit Kitty graphics: per-chunk tmux DCS wrapped transmit + virtual placements (U=1)
        // for BOTH inline images and the full-screen Zoom Viewer (`ZOOM_KITTY_IMAGE_ID`)!
        if kitty_images_enabled() {
            for vis in &visible_doc_images {
                if let Some(img) = self.loaded_images.get_mut(&vis.object_id) {
                    if !img.transmitted {
                        let seq = encode_kitty_transmit_png_chunked(img.kitty_id, &img.png_bytes);
                        let _ = stdout.write_all(seq.as_bytes());
                        img.transmitted = true;
                    }
                    if img.virtual_placement != Some((vis.cols, vis.rows)) {
                        let vp = encode_kitty_virtual_placement(img.kitty_id, vis.cols, vis.rows);
                        let _ = stdout.write_all(vp.as_bytes());
                        img.virtual_placement = Some((vis.cols, vis.rows));
                    }
                }
            }

            if zoom_payload != self.last_zoom_payload {
                let del_zoom = encode_kitty_delete_id(ZOOM_KITTY_IMAGE_ID);
                let _ = stdout.write_all(del_zoom.as_bytes());
                if let Some(ref zp) = zoom_payload {
                    if let Some(img) = self.loaded_images.get(&zp.object_id) {
                        let png_to_send = if zp.crop_w < img.width_px || zp.crop_h < img.height_px {
                            cropped_png_b64(
                                &img.png_bytes,
                                zp.crop_x,
                                zp.crop_y,
                                zp.crop_w,
                                zp.crop_h,
                            )
                            .map(|(b, _)| b)
                            .unwrap_or_else(|_| img.png_bytes.clone())
                        } else {
                            img.png_bytes.clone()
                        };
                        let seq = encode_kitty_zoom_transmit_and_place(
                            ZOOM_KITTY_IMAGE_ID,
                            &png_to_send,
                            zp.cols,
                            zp.rows,
                        );
                        let _ = stdout.write_all(seq.as_bytes());
                    }
                }
                self.last_zoom_payload = zoom_payload;
            }
        }

        let _ = stdout.flush();

        Ok(())
    }

    fn update_footer(&mut self) {
        self.footer.right_text = self
            .last_sync_at
            .map(|ts| format!("synced {} ", format_relative_time(Some(ts), Utc::now())));
        self.footer.marked_count = match self.active_view {
            ActiveView::Dashboard => self.marked_ids.len(),
            _ => 0,
        };
        let esc_label = if self.single_file_mode {
            "Quit"
        } else {
            "Back"
        };
        match &self.active_view {
            ActiveView::Dashboard => {
                let file_count = self.rows.iter().filter(|r| r.file().is_some()).count();
                let tab = match &self.active_search_query {
                    Some(q) => format!("Search \"{q}\""),
                    None => self.state.active_tab.label().to_string(),
                };
                self.footer.summary = format!(
                    "{tab} · {file_count} files [{}]",
                    self.state.type_filter.label()
                );
                self.footer.hints = vec![
                    KeyHint::enabled("↵/C-↵/S-↵", "Open"),
                    KeyHint::enabled("q/Q", "✦ AI"),
                    KeyHint::enabled("O", "Links"),
                    KeyHint::enabled("1-4/Tab", "Tabs"),
                    KeyHint::enabled("T", "Type"),
                    KeyHint::enabled("/", "Search"),
                    KeyHint::enabled("x", "Mark"),
                    KeyHint::enabled("m/*/z", "Read/Star/Snooze"),
                    KeyHint::enabled("n/N", "New"),
                    KeyHint::enabled("B", "Browser"),
                    KeyHint::enabled("Esc", "Quit"),
                ];
            }
            ActiveView::Doc(doc) => {
                if let Some(ed) = &doc.editor {
                    let unsaved = doc.flush_state.unsaved_op_count(ed.dirty_op_count);
                    let status = if doc.flush_state.has_failed() {
                        " · Save failed"
                    } else if doc.flush_state.is_saving() {
                        " · Saving..."
                    } else if unsaved > 0 {
                        " · Unsaved"
                    } else {
                        " · Saved"
                    };
                    self.footer.summary = format!(
                        "Doc · {} · {} · ¶ {}/{}{status}",
                        doc.file.name,
                        ed.mode_badge(),
                        ed.cursor_p + 1,
                        ed.paragraphs.len().max(1)
                    );
                    self.footer.hints = if ed.is_insert_mode() {
                        vec![
                            KeyHint::enabled("C-b/i/`/k", "Format/Link"),
                            KeyHint::enabled("C-↵", "Save"),
                            KeyHint::enabled("Tab/S-Tab", "Indent/Cell"),
                            KeyHint::enabled("Esc", "Normal"),
                            KeyHint::enabled("C-q", "Discard"),
                        ]
                    } else if ed.is_visual_mode() {
                        vec![
                            KeyHint::enabled("C-b/i/`/k", "Format/Link"),
                            KeyHint::enabled("d/c/y/p", "Edit"),
                            KeyHint::enabled("t", "Merge Cells"),
                            KeyHint::enabled("u/U/~", "Case"),
                            KeyHint::enabled("Esc", "Normal"),
                        ]
                    } else {
                        vec![
                            KeyHint::enabled("i/a/o", "Insert"),
                            KeyHint::enabled("v/V", "Visual"),
                            KeyHint::enabled("t", "Table"),
                            KeyHint::enabled("u/C-r", "Undo/Redo"),
                            KeyHint::enabled("C-↵", "Save"),
                            KeyHint::enabled("M", "Viewing"),
                            KeyHint::enabled("C-q", "Discard"),
                        ]
                    };
                } else {
                    let pane_lbl = match doc.pane_mode {
                        DocPaneMode::DocSplit => "Doc (split)",
                        DocPaneMode::CommentsSplit => "Comments",
                        DocPaneMode::DocFullWidth => "Doc (full)",
                    };
                    self.footer.summary = format!(
                        "Doc · {} · {pane_lbl} · L{}/{}",
                        doc.file.name,
                        doc.cursor_line + 1,
                        doc.rendered.lines.len().max(1)
                    );
                    self.footer.hints = if doc.pane_mode == DocPaneMode::CommentsSplit {
                        if self.focused_ai_thread_id.is_some() {
                            vec![
                                KeyHint::enabled("Tab", "Layout"),
                                KeyHint::enabled("q/Q", "✦ AI"),
                                KeyHint::enabled("r", "Follow up"),
                                KeyHint::enabled("w/W", "Resume CLI"),
                                KeyHint::enabled("D/X", "Dismiss"),
                                KeyHint::enabled("J/K", "Comments"),
                                KeyHint::enabled("Esc", esc_label),
                            ]
                        } else {
                            vec![
                                KeyHint::enabled("Tab", "Layout"),
                                KeyHint::enabled("J/K", "Thread"),
                                KeyHint::enabled("q/Q", "✦ AI"),
                                KeyHint::enabled("n/p", "Msg"),
                                KeyHint::enabled("r/i", "Reply/Edit"),
                                KeyHint::enabled("D/X", "Resolve/Del"),
                                KeyHint::enabled("C", "Filter"),
                                KeyHint::enabled("t/T", "Fold"),
                                KeyHint::enabled("↵", "Jump"),
                                KeyHint::enabled("Esc", esc_label),
                            ]
                        }
                    } else {
                        vec![
                            KeyHint::enabled("M/i", "Edit"),
                            KeyHint::enabled("q/Q", "✦ AI"),
                            KeyHint::enabled("Tab", "Comments"),
                            KeyHint::enabled("J/K", "Thread"),
                            KeyHint::enabled("o", "Outline"),
                            KeyHint::enabled("t", "Fold"),
                            KeyHint::enabled("v/V", "Visual"),
                            KeyHint::enabled("c/C", "Comment/Filter"),
                            KeyHint::enabled("[/]", "Width"),
                            KeyHint::enabled("P", "Images"),
                            KeyHint::enabled("O", "Links"),
                            KeyHint::enabled("Esc", esc_label),
                        ]
                    };
                }
            }
            ActiveView::Sheet(sheet) => {
                let tab_name = sheet
                    .workbook
                    .active()
                    .map(|g| g.title.as_str())
                    .unwrap_or("Sheet");
                let mode_lbl = if sheet.editing { "EDIT" } else { "VIEW" };
                let count_str = sheet
                    .count_prefix
                    .map(|n| format!(" · {n}_"))
                    .unwrap_or_default();
                let a1 = format_cell_a1(sheet.cursor_row, sheet.cursor_col);
                self.footer.summary = format!(
                    "Sheet · {} · [{tab_name}] · {a1} · {mode_lbl}{count_str}",
                    sheet.file.name,
                );
                self.footer.hints = if sheet.pane_mode == SheetPaneMode::CommentsSplit {
                    if self.focused_ai_thread_id.is_some() {
                        vec![
                            KeyHint::enabled("Tab", "Layout"),
                            KeyHint::enabled("q/Q", "✦ AI"),
                            KeyHint::enabled("r", "Follow up"),
                            KeyHint::enabled("w/W", "Resume CLI"),
                            KeyHint::enabled("D/X", "Dismiss"),
                            KeyHint::enabled("J/K", "Comments"),
                            KeyHint::enabled("Esc", esc_label),
                        ]
                    } else {
                        vec![
                            KeyHint::enabled("Tab", "Layout"),
                            KeyHint::enabled("J/K", "Thread"),
                            KeyHint::enabled("q/Q", "✦ AI"),
                            KeyHint::enabled("n/p", "Msg"),
                            KeyHint::enabled("r/i", "Reply/Edit"),
                            KeyHint::enabled("D/X", "Resolve/Del"),
                            KeyHint::enabled("C", "Filter"),
                            KeyHint::enabled("t/T", "Fold"),
                            KeyHint::enabled("↵", "Jump"),
                            KeyHint::enabled("Esc", esc_label),
                        ]
                    }
                } else if sheet.editing {
                    vec![
                        KeyHint::enabled("↵/i", "Edit Cell"),
                        KeyHint::enabled("b", "Format"),
                        KeyHint::enabled("t", "Table/Sort"),
                        KeyHint::enabled("C-k", "Link"),
                        KeyHint::enabled("N", "Note"),
                        KeyHint::enabled("y/p/d", "Yank/Paste/Cut"),
                        KeyHint::enabled("u/C-r", "Undo/Redo"),
                        KeyHint::enabled("C-↵", "Save"),
                        KeyHint::enabled("M", "Viewing"),
                        KeyHint::enabled("C-q", "Discard"),
                    ]
                } else {
                    vec![
                        KeyHint::enabled("M/↵", "Edit"),
                        KeyHint::enabled("q/Q", "✦ AI"),
                        KeyHint::enabled("I", "Editor"),
                        KeyHint::enabled(":", "GoTo"),
                        KeyHint::enabled("o/</>", "Tabs"),
                        KeyHint::enabled("W/|/=", "Wrap/Div/Fx"),
                        KeyHint::enabled("[/]", "Col Width"),
                        KeyHint::enabled("J/K/Tab", "Comments"),
                        KeyHint::enabled("O/p", "Links/Share"),
                        KeyHint::enabled("Esc", esc_label),
                    ]
                };
            }
        }
    }

    fn handle_text_prompt_submit(&mut self, purpose: PromptPurpose, value: String) {
        match purpose {
            PromptPurpose::DocLink => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(ed) = &mut doc.editor {
                        let p = ed.cursor_p;
                        let c = ed.cursor_c;
                        ed.apply_hyperlink_result(p, c, p, c, &value, &value);
                        self.toast_success("Attached link formatting");
                    }
                }
            }
            PromptPurpose::SheetAddTab => {
                if !value.is_empty() {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        sheet.pending_batch.queue_add_sheet(&value);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    self.spawn_flush_active_sheet();
                }
            }
            PromptPurpose::SheetRenameTab { sheet_id } => {
                if !value.is_empty() {
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        if let Some(grid) = sheet
                            .workbook
                            .sheets
                            .iter_mut()
                            .find(|g| g.sheet_id == sheet_id)
                        {
                            grid.title = value.clone();
                        }
                        sheet.pending_batch.queue_rename_sheet(sheet_id, &value);
                        sheet.last_edit_at = Some(Instant::now());
                    }
                    self.spawn_flush_active_sheet();
                }
            }
        }
    }

    fn apply_table_menu_action(&mut self, action: TableMenuAction) {
        let tb = self.table_menu_modal.table_block_idx;
        let ts = self.table_menu_modal.table_start_index;
        let row = self.table_menu_modal.row;
        let col = self.table_menu_modal.col;
        let rspan = self.table_menu_modal.row_span;
        let cspan = self.table_menu_modal.col_span;

        let (op, quiet_sync, label) = match action {
            TableMenuAction::InsertRowBelow => (
                TableStructuralOp::InsertRowBelow {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                },
                false,
                "Inserted table row below",
            ),
            TableMenuAction::InsertRowAbove => (
                TableStructuralOp::InsertRowAbove {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                },
                false,
                "Inserted table row above",
            ),
            TableMenuAction::DeleteRow => (
                TableStructuralOp::DeleteRow {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                },
                false,
                "Deleted table row",
            ),
            TableMenuAction::InsertColRight => (
                TableStructuralOp::InsertColRight {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                },
                false,
                "Inserted table column right",
            ),
            TableMenuAction::InsertColLeft => (
                TableStructuralOp::InsertColLeft {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                },
                false,
                "Inserted table column left",
            ),
            TableMenuAction::DeleteCol => (
                TableStructuralOp::DeleteCol {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                },
                false,
                "Deleted table column",
            ),
            TableMenuAction::MergeRight => (
                TableStructuralOp::MergeCells {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                    row_span: rspan,
                    col_span: cspan + 1,
                },
                true,
                "Merging with right cell...",
            ),
            TableMenuAction::MergeDown => (
                TableStructuralOp::MergeCells {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                    row_span: rspan + 1,
                    col_span: cspan,
                },
                true,
                "Merging with cell below...",
            ),
            TableMenuAction::Unmerge => (
                TableStructuralOp::UnmergeCells {
                    table_start_index: ts,
                    row_index: row,
                    col_index: col,
                    row_span: rspan,
                    col_span: cspan,
                },
                true,
                "Unmerging table cell...",
            ),
            TableMenuAction::None | TableMenuAction::Close => return,
        };

        // If dirty text edits exist, flush text first so the structural table op executes in a
        // subsequent batch rebuilt against fresh post-text coordinates (never stale table_start_index!).
        let has_dirty_text = matches!(
            &self.active_view,
            ActiveView::Doc(doc) if doc.editor.as_ref().is_some_and(|ed| ed.dirty)
        );
        if has_dirty_text && !self.offline {
            self.enqueue_and_dispatch_doc_flush(false, false);
        }

        if let ActiveView::Doc(doc) = &mut self.active_view {
            if let Some(ed) = &mut doc.editor {
                ed.apply_table_op(op, Some(tb));
            }
        }
        self.enqueue_and_dispatch_doc_flush(false, quiet_sync);
        self.toast_info(label);
    }

    fn apply_insert_table(&mut self, rows: usize, cols: usize) {
        // Flush any dirty text edits first so unsaved paragraphs settle before inserting a table!
        let has_dirty_text = matches!(
            &self.active_view,
            ActiveView::Doc(doc) if doc.editor.as_ref().is_some_and(|ed| ed.dirty)
        );
        if has_dirty_text && !self.offline {
            self.enqueue_and_dispatch_doc_flush(false, false);
        }

        let insert_idx = match &self.active_view {
            ActiveView::Doc(doc) => {
                let Some(ed) = doc.editor.as_ref() else {
                    return;
                };
                let segment_end = ed
                    .base_paragraphs
                    .iter()
                    .filter(|p| p.table_cell.is_none())
                    .filter_map(|p| p.orig_end_index)
                    .max()
                    .unwrap_or(2);
                // Use cursor paragraph's end index if saved, else nearest preceding saved anchor,
                // strictly clamped to `< segment_end` (`segment_end - 1`) to avoid HTTP 400!
                let raw_idx = ed
                    .paragraphs
                    .get(ed.cursor_p)
                    .and_then(|p| p.orig_end_index)
                    .or_else(|| {
                        ed.paragraphs[..ed.cursor_p.min(ed.paragraphs.len())]
                            .iter()
                            .rev()
                            .find_map(|p| p.orig_end_index)
                    })
                    .unwrap_or(1);
                let safe_max = (segment_end - 1).max(1);
                raw_idx.min(safe_max).max(1)
            }
            _ => return,
        };
        if let ActiveView::Doc(doc) = &mut self.active_view {
            if let Some(ed) = &mut doc.editor {
                ed.apply_table_op(
                    TableStructuralOp::InsertTable {
                        index: insert_idx,
                        rows,
                        cols,
                    },
                    None,
                );
            }
        }
        self.enqueue_and_dispatch_doc_flush(false, true);
        self.toast_info(format!("Inserting {rows}×{cols} table..."));
    }

    /// Snapshot live edits into the serialized `DocFlushState` queue and dispatch if idle.
    fn enqueue_and_dispatch_doc_flush(&mut self, force_no_rev: bool, needs_quiet_sync: bool) {
        if self.offline {
            self.toast_warning("Offline mode — cannot save to Google Docs");
            return;
        }
        if self.clients.is_none() {
            return;
        }
        let dispatch = {
            let ActiveView::Doc(doc) = &mut self.active_view else {
                return;
            };
            if let Some(ed) = &mut doc.editor {
                let id = doc.flush_state.alloc_id();
                if let Some(batch) = ed.take_flush_batch(id, force_no_rev, needs_quiet_sync) {
                    doc.flush_state.enqueue(batch);
                }
            }
            doc.flush_state
                .take_next_dispatch()
                .map(|b| (doc.file.id.clone(), doc.doc.revision_id.clone(), b))
        };
        if let Some((file_id, rev, batch)) = dispatch {
            self.dispatch_doc_flush_batch(file_id, rev, batch);
        }
    }

    fn retry_failed_doc_flush(&mut self, force_no_rev: bool) {
        if self.offline || self.clients.is_none() {
            return;
        }
        let dispatch = {
            let ActiveView::Doc(doc) = &mut self.active_view else {
                return;
            };
            doc.flush_state
                .retry_failed(force_no_rev)
                .map(|b| (doc.file.id.clone(), doc.doc.revision_id.clone(), b))
        };
        if let Some((file_id, rev, batch)) = dispatch {
            self.toast_info("Retrying failed save batch...");
            self.dispatch_doc_flush_batch(file_id, rev, batch);
        }
    }

    fn dispatch_doc_flush_batch(
        &mut self,
        file_id: String,
        doc_rev: Option<String>,
        batch: DocFlushBatch,
    ) {
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let target_rev = if batch.force_no_rev { None } else { doc_rev };
        let batch_id = batch.id;
        let active_tab = batch.tab_idx;
        let needs_quiet_sync = batch.needs_quiet_sync;
        let base_paragraphs = batch.base_paragraphs;
        let local_paragraphs = batch.target_paragraphs;
        let table_ops = batch.table_ops;
        let requests = batch.requests;

        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients
                .docs
                .batch_update(&file_id, target_rev.as_deref(), requests)
                .await
            {
                Ok(res) => {
                    // Fast save path (< 350ms on 10+ page docs!): if no structural table ops
                    // occurred and Docs returned the new `requiredRevisionId`, compute exact
                    // post-save UTF-16 coordinates locally and SKIP the extra `documents.get`!
                    if !needs_quiet_sync && table_ops.is_empty() {
                        if let (Some(new_rev), Some(post_paras)) = (
                            res.revision_id,
                            compute_post_save_paragraphs(&base_paragraphs, &local_paragraphs),
                        ) {
                            let _ = tx.send(BgEvent::DocSavedFast {
                                file_id,
                                batch_id,
                                tab_idx: active_tab,
                                new_revision_id: new_rev,
                                committed_paragraphs: post_paras,
                                rebased: false,
                            });
                            return;
                        }
                    }
                    match clients.docs.get_document(&file_id).await {
                        Ok((fresh, raw_bytes)) => {
                            let _ = tx.send(BgEvent::DocSaved {
                                file_id,
                                batch_id,
                                doc: Box::new(fresh),
                                raw_bytes,
                                rebased: false,
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(BgEvent::DocBatchFailed {
                                file_id,
                                batch_id,
                                error: format!("Post-save fetch: {err:#}"),
                            });
                        }
                    }
                }
                Err(DocsWriteError::RevisionConflict(_)) => {
                    match clients.docs.get_document(&file_id).await {
                        Ok((remote_raw, raw_bytes)) => {
                            let remote_parsed = ParsedDocument::from_google_doc(&remote_raw);
                            match rebase_edits_against_remote(
                                &base_paragraphs,
                                &local_paragraphs,
                                &table_ops,
                                &remote_parsed,
                                active_tab,
                            ) {
                                RebaseOutcome::CleanRebase {
                                    rebased_requests,
                                    new_revision_id,
                                } => {
                                    match clients
                                        .docs
                                        .batch_update(
                                            &file_id,
                                            new_revision_id.as_deref(),
                                            rebased_requests,
                                        )
                                        .await
                                    {
                                        Ok(_) => match clients.docs.get_document(&file_id).await {
                                            Ok((fresh, fresh_bytes)) => {
                                                let _ = tx.send(BgEvent::DocSaved {
                                                    file_id,
                                                    batch_id,
                                                    doc: Box::new(fresh),
                                                    raw_bytes: fresh_bytes,
                                                    rebased: true,
                                                });
                                            }
                                            Err(err) => {
                                                let _ = tx.send(BgEvent::DocBatchFailed {
                                                    file_id,
                                                    batch_id,
                                                    error: format!("Rebased fetch failed: {err:#}"),
                                                });
                                            }
                                        },
                                        Err(err) => {
                                            let _ = tx.send(BgEvent::DocBatchFailed {
                                                file_id,
                                                batch_id,
                                                error: format!("Rebased save failed: {err}"),
                                            });
                                        }
                                    }
                                }
                                RebaseOutcome::Conflict {
                                    conflicting_snippets,
                                    ..
                                } => {
                                    let _ = tx.send(BgEvent::DocConflict {
                                        file_id,
                                        batch_id,
                                        snippets: conflicting_snippets,
                                        remote_doc: Box::new(remote_raw),
                                        raw_bytes,
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(BgEvent::DocBatchFailed {
                                file_id,
                                batch_id,
                                error: format!("Conflict reload failed: {err:#}"),
                            });
                        }
                    }
                }
                Err(DocsWriteError::Other(err)) => {
                    let _ = tx.send(BgEvent::DocBatchFailed {
                        file_id,
                        batch_id,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    }

    /// External `$EDITOR` / Neovim multi-tab Markdown round-trip (`I`).
    /// Cleanly suspends TUI (resets cursor shape/OSC 12, disables mouse/raw/Kitty kbd, leaves
    /// alternate screen), launches `$VISUAL` / `$EDITOR` / `nvim` with `-p +tabnext +line`,
    /// restores TUI & Kitty image cache on return, and syncs modified tabs via minimal Myers-diff
    /// `docs.batchUpdate` with `writeControl.targetRevisionId` conflict retry!
    async fn run_external_editor_roundtrip(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        req: PendingExternalEditor,
    ) {
        let Some(clients) = self.clients.clone() else {
            self.toast_warning("Not authenticated — cannot sync external edits");
            return;
        };
        let (doc_snapshot, file_id) = match &self.active_view {
            ActiveView::Doc(d) if d.file.id == req.file_id => (d.doc.clone(), d.file.id.clone()),
            _ => return,
        };
        if doc_snapshot.tabs.is_empty() {
            return;
        }

        // 1. Export all tabs to sanitized `<TabTitle>.md` files in a private temp dir
        let tmp_dir = std::env::temp_dir().join(format!(
            "gdocs-dash-edit-{}-{}",
            std::process::id(),
            Utc::now().timestamp_millis()
        ));
        if let Err(err) = std::fs::create_dir_all(&tmp_dir) {
            self.toast_error(format!("Failed to create temp edit dir: {err}"));
            return;
        }
        let mut used_names = HashSet::new();
        let mut exports: Vec<ExportedTabMarkdown> = Vec::with_capacity(doc_snapshot.tabs.len());
        let mut paths: Vec<PathBuf> = Vec::with_capacity(doc_snapshot.tabs.len());

        for (ti, tab) in doc_snapshot.tabs.iter().enumerate() {
            let fname = sanitize_tab_filename(&tab.title, ti, &mut used_names);
            let exp = export_tab_to_markdown(ti, tab, fname.clone());
            let fpath = tmp_dir.join(&fname);
            if let Err(err) = std::fs::write(&fpath, &exp.markdown) {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                self.toast_error(format!("Failed to write temp markdown: {err}"));
                return;
            }
            paths.push(fpath);
            exports.push(exp);
        }

        let active_tab_idx = req.active_tab.min(exports.len().saturating_sub(1));
        let cursor_md_line = exports[active_tab_idx]
            .block_line_starts
            .get(&req.cursor_block_idx)
            .copied()
            .unwrap_or(1);

        // 2. Suspend TUI cleanly (reset cursor/OSC 12, pop Kitty kbd, disable bracketed paste/focus/mouse/raw, leave alt screen)
        {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(b"\x1b[0 q\x1b]112\x07");
            let _ = delete_kitty_images(&mut stdout);
            let _ = pop_kitty_keyboard_flags(&mut stdout);
            let _ = crossterm::execute!(
                stdout,
                DisableBracketedPaste,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            let _ = stdout.flush();
        }
        self.last_cursor_appearance = CursorAppearance::Default;

        // 3. Launch external `$EDITOR` -> `$VISUAL` -> `vi` with inherited stdio
        let editor = resolve_editor_cmd(None);
        let mut editor_args: Vec<String> = Vec::new();
        if is_vim_like_editor(&editor) {
            if paths.len() > 1 {
                editor_args.push("-p".to_string());
            }
            if active_tab_idx > 0 {
                editor_args.push(format!("+tabnext {}", active_tab_idx + 1));
            }
            editor_args.push(format!("+{cursor_md_line}"));
            for p in &paths {
                editor_args.push(p.to_string_lossy().into_owned());
            }
        } else {
            if editor_supports_plus_line(&editor) {
                editor_args.push(format!("+{cursor_md_line}"));
            }
            if let Some(p) = paths.get(active_tab_idx) {
                editor_args.push(p.to_string_lossy().into_owned());
            }
            for (i, p) in paths.iter().enumerate() {
                if i != active_tab_idx {
                    editor_args.push(p.to_string_lossy().into_owned());
                }
            }
        }

        let status_res = run_editor_foreground(&editor, &editor_args, None, &[]);

        // 4. Restore TUI cleanly + invalidate Kitty image transmission state
        {
            let mut stdout = io::stdout();
            let _ = enable_raw_mode();
            let _ = crossterm::execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste,
                EnableFocusChange
            );
            let _ = push_kitty_keyboard_flags(&mut stdout);
            let _ = stdout.flush();
        }
        for img in self.loaded_images.values_mut() {
            img.transmitted = false;
            img.virtual_placement = None;
        }
        self.last_zoom_payload = None;
        let _ = terminal.clear();

        let status = match status_res {
            Ok(s) => s,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                self.toast_error(format!("Failed to launch {editor}: {err}"));
                return;
            }
        };
        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            self.toast_warning(format!("{editor} exited with {status} — edits not synced"));
            return;
        }

        // 5. Read modified `.md` files and sync each changed tab via Myers-diff `docs.batchUpdate`
        let mut modified_tabs: Vec<(usize, String, Vec<crate::docs::diff_ot::AtomicInlineKind>)> =
            Vec::new();
        for (exp, fpath) in exports.into_iter().zip(paths.iter()) {
            if let Ok(edited_md) = std::fs::read_to_string(fpath) {
                if edited_md != exp.markdown {
                    modified_tabs.push((exp.tab_idx, edited_md, exp.atomic_registry));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);

        if modified_tabs.is_empty() {
            self.toast_info("No changes made in external editor");
            return;
        }

        let mut all_requests = Vec::new();
        for (ti, edited_md, registry) in &modified_tabs {
            if let Some(orig_tab) = doc_snapshot.tabs.get(*ti) {
                let tab_reqs = diff_markdown_to_batch_requests(orig_tab, edited_md, registry);
                all_requests.extend(tab_reqs);
            }
        }
        if all_requests.is_empty() {
            self.toast_info("No document changes detected");
            return;
        }

        let target_rev = doc_snapshot.revision_id.clone();
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        self.toast_info(format!(
            "Syncing {} external editor change(s)...",
            all_requests.len()
        ));
        tokio::spawn(async move {
            match clients
                .docs
                .batch_update(&file_id, target_rev.as_deref(), all_requests)
                .await
            {
                Ok(_) => match clients.docs.get_document(&file_id).await {
                    Ok((fresh, raw_bytes)) => {
                        let _ = tx.send(BgEvent::DocSaved {
                            file_id,
                            batch_id: 0,
                            doc: Box::new(fresh),
                            raw_bytes,
                            rebased: false,
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(BgEvent::ApiError(format!(
                            "Post-editor fetch failed: {err:#}"
                        )));
                    }
                },
                Err(DocsWriteError::RevisionConflict(_)) => {
                    // Item 22: True 3-way Patience rebase (`doc_snapshot -> edited_md` onto `remote_parsed`)
                    // so concurrent collaborator edits are preserved instead of overwritten!
                    match clients.docs.get_document(&file_id).await {
                        Ok((remote_raw, _)) => {
                            let remote_parsed = ParsedDocument::from_google_doc(&remote_raw);
                            let mut retry_reqs = Vec::new();
                            let mut conflict_snippets = Vec::new();
                            for (ti, edited_md, registry) in &modified_tabs {
                                if let Some(orig_tab) = doc_snapshot.tabs.get(*ti) {
                                    let (base_all, edited_all) =
                                        align_markdown_to_editable_paragraphs(
                                            orig_tab, edited_md, registry,
                                        );
                                    match rebase_edits_against_remote(
                                        &base_all,
                                        &edited_all,
                                        &[],
                                        &remote_parsed,
                                        *ti,
                                    ) {
                                        RebaseOutcome::CleanRebase {
                                            rebased_requests, ..
                                        } => {
                                            retry_reqs.extend(rebased_requests);
                                        }
                                        RebaseOutcome::Conflict {
                                            conflicting_snippets,
                                            ..
                                        } => {
                                            conflict_snippets.extend(conflicting_snippets);
                                        }
                                    }
                                }
                            }
                            if !conflict_snippets.is_empty() {
                                let _ = tx.send(BgEvent::ApiError(format!(
                                    "Editor conflict with concurrent remote edits on: {}",
                                    conflict_snippets.join("; ")
                                )));
                                return;
                            }
                            match clients
                                .docs
                                .batch_update(
                                    &file_id,
                                    remote_parsed.revision_id.as_deref(),
                                    retry_reqs,
                                )
                                .await
                            {
                                Ok(_) => match clients.docs.get_document(&file_id).await {
                                    Ok((fresh, fresh_bytes)) => {
                                        let _ = tx.send(BgEvent::DocSaved {
                                            file_id,
                                            batch_id: 0,
                                            doc: Box::new(fresh),
                                            raw_bytes: fresh_bytes,
                                            rebased: true,
                                        });
                                    }
                                    Err(err) => {
                                        let _ = tx.send(BgEvent::ApiError(format!(
                                            "Post-editor fetch failed: {err:#}"
                                        )));
                                    }
                                },
                                Err(err) => {
                                    let _ = tx.send(BgEvent::ApiError(format!(
                                        "Editor rebased save failed: {err}"
                                    )));
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(BgEvent::ApiError(format!(
                                "Editor conflict reload failed: {err:#}"
                            )));
                        }
                    }
                }
                Err(DocsWriteError::Other(err)) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Editor save failed: {err:#}")));
                }
            }
        });
    }

    /// Cleanly suspends TUI, exports the active worksheet populated matrix to a temp `.tsv` via
    /// RFC4180 encoding, launches `$VISUAL` / `$EDITOR` / `nvim +{row+1}`, restores TUI + Kitty
    /// image cache, diffs cell-by-cell against the original matrix, and flushes ONLY changed cells!
    async fn run_external_sheet_editor_roundtrip(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        req: PendingExternalSheetEditor,
    ) {
        let (orig_matrix, tab_title) = match &self.active_view {
            ActiveView::Sheet(sheet) if sheet.file.id == req.file_id => {
                let Some(grid) = sheet.workbook.sheets.get(req.sheet_idx) else {
                    return;
                };
                let max_r = grid.last_populated_row().max(req.cursor_row);
                let max_c = grid.last_populated_col().max(req.cursor_col);
                let mut rows = Vec::with_capacity(max_r + 1);
                for r in 0..=max_r {
                    let mut row = Vec::with_capacity(max_c + 1);
                    for c in 0..=max_c {
                        row.push(grid.editable_value(r, c));
                    }
                    rows.push(row);
                }
                (rows, grid.title.clone())
            }
            _ => return,
        };

        let tmp_dir = std::env::temp_dir().join(format!(
            "gdocs-dash-sheet-{}-{}",
            std::process::id(),
            Utc::now().timestamp_millis()
        ));
        if let Err(err) = std::fs::create_dir_all(&tmp_dir) {
            self.toast_error(format!("Failed to create temp TSV dir: {err}"));
            return;
        }
        let mut used = HashSet::new();
        let base_name = sanitize_tab_filename(&tab_title, req.sheet_idx, &mut used);
        let tsv_name = base_name.trim_end_matches(".md").to_string() + ".tsv";
        let tsv_path = tmp_dir.join(tsv_name);
        let tsv_content = encode_tsv_rfc4180(&orig_matrix);
        if let Err(err) = std::fs::write(&tsv_path, &tsv_content) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            self.toast_error(format!("Failed to write temp TSV: {err}"));
            return;
        }

        // Suspend TUI cleanly
        {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(b"\x1b[0 q\x1b]112\x07");
            let _ = delete_kitty_images(&mut stdout);
            let _ = pop_kitty_keyboard_flags(&mut stdout);
            let _ = crossterm::execute!(
                stdout,
                DisableBracketedPaste,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            let _ = stdout.flush();
        }
        self.last_cursor_appearance = CursorAppearance::Default;

        // Launch `$EDITOR` -> `$VISUAL` -> `vi`
        let editor = resolve_editor_cmd(None);
        let mut editor_args: Vec<String> = Vec::new();
        if editor_supports_plus_line(&editor) {
            editor_args.push(format!("+{}", req.cursor_row + 1));
        }
        editor_args.push(tsv_path.to_string_lossy().into_owned());

        let status_res = run_editor_foreground(&editor, &editor_args, None, &[]);

        // Restore TUI cleanly + invalidate Kitty image transmission state
        {
            let mut stdout = io::stdout();
            let _ = enable_raw_mode();
            let _ = crossterm::execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste,
                EnableFocusChange
            );
            let _ = push_kitty_keyboard_flags(&mut stdout);
            let _ = stdout.flush();
        }
        for img in self.loaded_images.values_mut() {
            img.transmitted = false;
            img.virtual_placement = None;
        }
        self.last_zoom_payload = None;
        let _ = terminal.clear();

        let edited_raw = std::fs::read_to_string(&tsv_path).ok();
        let _ = std::fs::remove_dir_all(&tmp_dir);

        match status_res {
            Ok(st) if st.success() => {}
            Ok(st) => {
                self.toast_warning(format!("Editor exited with status {st}; skipping TSV sync"));
                return;
            }
            Err(err) => {
                self.toast_error(format!("Failed to launch `{editor}`: {err}"));
                return;
            }
        }

        let Some(edited) = edited_raw else {
            return;
        };
        let new_matrix = parse_tsv_rfc4180(&edited);
        let max_rows = orig_matrix.len().max(new_matrix.len());
        let mut diffs: Vec<(usize, usize, String)> = Vec::new();
        for r in 0..max_rows {
            let old_row = orig_matrix.get(r).map(Vec::as_slice).unwrap_or(&[]);
            let new_row = new_matrix.get(r).map(Vec::as_slice).unwrap_or(&[]);
            let max_cols = old_row.len().max(new_row.len());
            for c in 0..max_cols {
                let old_v = old_row.get(c).map(String::as_str).unwrap_or("");
                let new_v = new_row.get(c).map(String::as_str).unwrap_or("");
                if old_v != new_v {
                    diffs.push((r, c, new_v.to_string()));
                }
            }
        }

        if diffs.is_empty() {
            self.toast_info("No TSV cell changes detected");
            return;
        }
        let n = diffs.len();
        if let ActiveView::Sheet(sheet) = &mut self.active_view {
            if sheet.file.id == req.file_id {
                sheet.apply_cell_edits(diffs);
            }
        }
        self.toast_info(format!("Syncing {n} changed cell(s) from editor..."));
        self.spawn_flush_active_sheet();
    }

    /// Auto-reveal the Comments sidebar on wide terminals when opening an inline New Comment or
    /// Reply composer (`>= 60` cols for Docs, `>= 76` cols for Sheets) and expand the parent thread.
    fn ensure_comments_sidebar_visible_for_inline(&mut self, reply_comment_id: Option<&str>) {
        let me = self.current_user().cloned();
        match &mut self.active_view {
            ActiveView::Doc(doc) if self.last_term_width >= 60 => {
                if doc.pane_mode == DocPaneMode::DocFullWidth {
                    doc.pane_mode = DocPaneMode::CommentsSplit;
                    doc.user_overrode_pane = true;
                }
                if doc.comment_cfg.base == CommentBaseFilter::Hidden {
                    doc.comment_cfg.base = CommentBaseFilter::OpenOnly;
                    doc.recompute_comment_views(me.as_ref());
                }
                if let Some(cid) = reply_comment_id {
                    if let Some(item) = doc
                        .displayed_comments
                        .iter()
                        .find(|d| d.comment.id == cid)
                        .cloned()
                    {
                        doc.comments_sidebar.expand_thread(&item);
                    }
                }
            }
            ActiveView::Sheet(sheet) if self.last_term_width >= 76 => {
                if sheet.pane_mode == SheetPaneMode::GridFull {
                    sheet.pane_mode = SheetPaneMode::CommentsSplit;
                    sheet.user_overrode_pane = true;
                }
                if sheet.comment_cfg.base == CommentBaseFilter::Hidden {
                    sheet.comment_cfg.base = CommentBaseFilter::OpenOnly;
                    sheet.recompute_comment_views(me.as_ref());
                }
                if let Some(cid) = reply_comment_id {
                    if let Some(item) = sheet
                        .displayed_comments
                        .iter()
                        .find(|d| d.comment.id == cid)
                        .cloned()
                    {
                        sheet.comments_sidebar.expand_thread(&item);
                    }
                }
            }
            _ => {}
        }
    }

    /// Collect links for a file selected on the Dashboard: the file's own URL, links in cached
    /// comments, and links in cached document tabs (for Docs).
    fn dashboard_links_for_file(&self, file: &DriveFile) -> Vec<LinkItem> {
        let mut seed = vec![LinkItem::new(file.name.clone(), file.web_url())];
        let mut comment_text = String::new();
        if let Some(comments) = self.cache.get_comments(&file.id) {
            for c in comments {
                if c.deleted {
                    continue;
                }
                comment_text.push_str(&c.content);
                comment_text.push('\n');
                for r in &c.replies {
                    if !r.deleted {
                        comment_text.push_str(&r.content);
                        comment_text.push('\n');
                    }
                }
            }
        }
        if file.kind == FileKind::Doc {
            if let Some(raw_bytes) = self.cache.read_doc_json(&file.id) {
                if let Ok(raw_doc) = serde_json::from_slice::<GoogleDocument>(&raw_bytes) {
                    let parsed = ParsedDocument::from_google_doc(&raw_doc);
                    for tab in parsed.tabs {
                        seed.extend(tab.links);
                    }
                }
            }
        }
        LinkPickerModal::extract_links(&comment_text, &seed)
    }

    // -----------------------------------------------------------------------
    // Wave 4 AI Integrations (`AgyModal` on Dashboard + Inline `✦ AI` Threads)
    // -----------------------------------------------------------------------

    fn open_dashboard_agy_modal(&mut self, file: &DriveFile, default_new_tab: bool) {
        let mut resume_targets = Vec::new();
        if let Some(threads) = self.state.ai_threads.get(&file.id) {
            for t in threads {
                if let Some(ref cid) = t.conversation_id {
                    let preview = t
                        .turns
                        .first()
                        .map(|turn| crate::ui::dashboard::truncate_str(&turn.question, 34))
                        .unwrap_or_else(|| "AI thread".to_string());
                    resume_targets.push(AgyTarget::ResumeConversation {
                        conversation_id: cid.clone(),
                        label: preview,
                        detail: format!("{} turn(s)", t.turns.len()),
                        new_tab: default_new_tab,
                    });
                }
            }
        }
        let ctx = build_dashboard_agy_context(file, None);
        self.agy_modal
            .open_with_context(ctx, default_new_tab, resume_targets);

        let tx_panes = self.bg_tx.clone();
        tokio::spawn(async move {
            let panes = discover_live_agy_panes().await;
            let _ = tx_panes.send(BgEvent::AgyPanesLoaded(panes));
        });
        let tx_models = self.bg_tx.clone();
        tokio::spawn(async move {
            let models = fetch_agy_models("agy").await;
            let _ = tx_models.send(BgEvent::AgyModelsLoaded(models));
        });
    }

    fn run_agy_prompt_external_editor(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) {
        let tmp_path =
            std::env::temp_dir().join(format!("gdocs-dash-agy-prompt-{}.md", std::process::id()));
        let _ = std::fs::write(&tmp_path, self.agy_modal.prompt_input.text());
        {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(b"\x1b[0 q\x1b]112\x07");
            let _ = delete_kitty_images(&mut stdout);
            let _ = pop_kitty_keyboard_flags(&mut stdout);
            let _ = crossterm::execute!(
                stdout,
                DisableBracketedPaste,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            let _ = stdout.flush();
        }
        self.last_cursor_appearance = CursorAppearance::Default;

        let editor = resolve_editor_cmd(None);
        let args = vec![tmp_path.to_string_lossy().into_owned()];
        let status_res = run_editor_foreground(&editor, &args, None, &[]);

        {
            let mut stdout = io::stdout();
            let _ = enable_raw_mode();
            let _ = crossterm::execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste,
                EnableFocusChange
            );
            let _ = push_kitty_keyboard_flags(&mut stdout);
            let _ = stdout.flush();
        }
        for img in self.loaded_images.values_mut() {
            img.transmitted = false;
            img.virtual_placement = None;
        }
        let _ = terminal.clear();

        if matches!(status_res, Ok(st) if st.success()) {
            if let Ok(updated) = std::fs::read_to_string(&tmp_path) {
                self.agy_modal.prompt_input.set_text(updated.trim_end());
            }
        }
        let _ = std::fs::remove_file(&tmp_path);
    }

    fn open_ai_ask_composer(&mut self) {
        let anchor_quote = match &mut self.active_view {
            ActiveView::Doc(doc) => {
                if doc.pane_mode == DocPaneMode::CommentsSplit {
                    None
                } else if doc.visual != DocVisualMode::None {
                    let q = doc.selected_or_line_text();
                    doc.visual = DocVisualMode::None;
                    if q.trim().is_empty() {
                        None
                    } else {
                        Some(q)
                    }
                } else {
                    let q = doc.cursor_paragraph_text();
                    if q.trim().is_empty() {
                        None
                    } else {
                        Some(q)
                    }
                }
            }
            ActiveView::Sheet(sheet) => {
                if sheet.pane_mode == SheetPaneMode::CommentsSplit {
                    None
                } else if let Some((ar, ac)) = sheet.visual_anchor.take() {
                    let (r0, r1) = (ar.min(sheet.cursor_row), ar.max(sheet.cursor_row));
                    let (c0, c1) = (ac.min(sheet.cursor_col), ac.max(sheet.cursor_col));
                    Some(format!(
                        "{}:{}",
                        format_cell_a1(r0, c0),
                        format_cell_a1(r1, c1)
                    ))
                } else {
                    let a1 = format_cell_a1(sheet.cursor_row, sheet.cursor_col);
                    let val = sheet
                        .workbook
                        .active()
                        .map(|g| g.display_value(sheet.cursor_row, sheet.cursor_col))
                        .unwrap_or_default();
                    if val.trim().is_empty() {
                        Some(a1)
                    } else {
                        Some(format!("{a1}: {}", val.trim()))
                    }
                }
            }
            ActiveView::Dashboard => return,
        };
        self.ai_composer.open_new(anchor_quote);
        self.ensure_comments_sidebar_visible_for_inline(None);
        let tx_models = self.bg_tx.clone();
        tokio::spawn(async move {
            let models = fetch_agy_models("agy").await;
            let _ = tx_models.send(BgEvent::AgyModelsLoaded(models));
        });
    }

    fn open_ai_follow_up_for_focused(&mut self) {
        let Some(doc_id) = self.active_doc_or_sheet_id() else {
            return;
        };
        let Some(tid) = self.focused_ai_thread_id.clone() else {
            return;
        };
        let cid = self
            .state
            .ai_threads
            .get(&doc_id)
            .and_then(|list| list.iter().find(|t| t.id == tid))
            .and_then(|t| t.conversation_id.clone());
        self.ai_composer.open_follow_up(tid, cid);
        self.ensure_comments_sidebar_visible_for_inline(None);
    }

    fn active_doc_or_sheet_id(&self) -> Option<String> {
        match &self.active_view {
            ActiveView::Doc(d) => Some(d.file.id.clone()),
            ActiveView::Sheet(s) => Some(s.file.id.clone()),
            ActiveView::Dashboard => None,
        }
    }

    fn cycle_focused_ai_thread(&mut self) {
        let Some(doc_id) = self.active_doc_or_sheet_id() else {
            return;
        };
        let ids: Vec<String> = self
            .state
            .ai_threads
            .get(&doc_id)
            .map(|list| list.iter().map(|t| t.id.clone()).collect())
            .unwrap_or_default();
        if ids.is_empty() {
            self.toast_info("No ✦ AI threads on this file yet (press q to ask)");
            return;
        }
        let next_idx = match self.focused_ai_thread_id.as_deref() {
            Some(cur) => ids
                .iter()
                .position(|id| id == cur)
                .map(|i| (i + 1) % ids.len())
                .unwrap_or(0),
            None => 0,
        };
        self.focused_ai_thread_id = Some(ids[next_idx].clone());
        match &mut self.active_view {
            ActiveView::Doc(doc) => {
                doc.pane_mode = DocPaneMode::CommentsSplit;
                doc.user_overrode_pane = true;
                doc.comments_sidebar.pending_scroll_to_selected = false;
                doc.comments_sidebar.pending_scroll_to_ai = true;
            }
            ActiveView::Sheet(sheet) => {
                sheet.pane_mode = SheetPaneMode::CommentsSplit;
                sheet.user_overrode_pane = true;
                sheet.comments_sidebar.pending_scroll_to_selected = false;
                sheet.comments_sidebar.pending_scroll_to_ai = true;
            }
            ActiveView::Dashboard => {}
        }
    }

    fn resume_focused_ai_thread_in_kmux(&mut self, new_tab: bool) {
        let Some(doc_id) = self.active_doc_or_sheet_id() else {
            return;
        };
        let Some(tid) = self.focused_ai_thread_id.as_deref() else {
            return;
        };
        let found = self
            .state
            .ai_threads
            .get(&doc_id)
            .and_then(|list| list.iter().find(|t| t.id == tid))
            .map(|t| (t.conversation_id.clone(), t.model.clone()));
        let Some((Some(cid), model)) = found else {
            self.toast_warning("AI thread has no agy conversation ID yet — wait for response");
            return;
        };
        let title = match &self.active_view {
            ActiveView::Doc(d) => format!("agy: {}", d.file.name),
            ActiveView::Sheet(s) => format!("agy: {}", s.file.name),
            ActiveView::Dashboard => "agy".to_string(),
        };
        let (ok, msg) = resume_agy_conversation_in_kmux(&cid, model, title, new_tab);
        if ok {
            self.toast_success(format!("✦ {msg}"));
        } else {
            self.toast_error(msg);
        }
    }

    fn delete_focused_ai_thread(&mut self) {
        let Some(doc_id) = self.active_doc_or_sheet_id() else {
            return;
        };
        let Some(tid) = self.focused_ai_thread_id.take() else {
            return;
        };
        if let Some(handle) = self.ai_stream_tasks.remove(&tid) {
            handle.abort();
        }
        if let Some(list) = self.state.ai_threads.get_mut(&doc_id) {
            list.retain(|t| t.id != tid);
            if let Some(first) = list.first() {
                self.focused_ai_thread_id = Some(first.id.clone());
            }
        }
        let _ = self.state.save(&self.paths.state_file);
        self.toast_info("Dismissed ✦ AI thread");
    }

    fn submit_ai_question(
        &mut self,
        kind: AiComposerKind,
        question: String,
        model: Option<String>,
    ) {
        let Some(doc_id) = self.active_doc_or_sheet_id() else {
            return;
        };
        let ai_ctx_dir = self.paths.data_dir.join("ai_context");

        let (thread_id, conversation_id, prompt) = match kind {
            AiComposerKind::NewQuestion { anchor_quote } => {
                let prompt = match &self.active_view {
                    ActiveView::Doc(doc) => build_doc_ai_prompt(
                        &doc.file,
                        &doc.doc,
                        doc.active_tab,
                        anchor_quote.as_deref(),
                        &question,
                        &ai_ctx_dir,
                    ),
                    ActiveView::Sheet(sheet) => build_sheet_ai_prompt(
                        &sheet.file,
                        &sheet.workbook,
                        anchor_quote.as_deref(),
                        sheet.cursor_row,
                        sheet.cursor_col,
                        &question,
                        &ai_ctx_dir,
                    ),
                    ActiveView::Dashboard => return,
                };
                let tid = format!("ai-{}", Utc::now().timestamp_millis());
                let new_thread = AiThread {
                    id: tid.clone(),
                    conversation_id: None,
                    doc_id: doc_id.clone(),
                    anchor_quote,
                    model: model.clone(),
                    turns: Vec::new(),
                    pending_question: Some(question),
                    streaming_buffer: String::new(),
                    running: true,
                    error: None,
                    updated_at: Utc::now(),
                };
                let list = self.state.ai_threads.entry(doc_id.clone()).or_default();
                list.insert(0, new_thread);
                self.focused_ai_thread_id = Some(tid.clone());
                (tid, None, prompt)
            }
            AiComposerKind::FollowUp {
                thread_id,
                conversation_id,
            } => {
                if let Some(list) = self.state.ai_threads.get_mut(&doc_id) {
                    if let Some(t) = list.iter_mut().find(|t| t.id == thread_id) {
                        t.pending_question = Some(question.clone());
                        t.streaming_buffer.clear();
                        t.running = true;
                        t.error = None;
                        t.updated_at = Utc::now();
                        if model.is_some() {
                            t.model = model.clone();
                        }
                    }
                }
                self.focused_ai_thread_id = Some(thread_id.clone());
                (thread_id, conversation_id, question)
            }
        };

        if let Some(prev) = self.ai_stream_tasks.remove(&thread_id) {
            prev.abort();
        }
        let cfg = AgyRunConfig {
            binary: "agy".to_string(),
            model: model.or_else(|| Some(DEFAULT_FAST_MODEL.to_string())),
            effort: None,
            timeout_secs: 90,
            conversation_id,
            disable_slash_commands: true,
        };
        let (stream_tx, mut stream_rx) = mpsc::unbounded_channel();
        let child_handle = spawn_agy_stream(cfg, prompt, stream_tx);
        let bg_tx = self.bg_tx.clone();
        let doc_id_clone = doc_id.clone();
        let tid_clone = thread_id.clone();
        let relay = tokio::spawn(async move {
            while let Some(ev) = stream_rx.recv().await {
                if bg_tx
                    .send(BgEvent::AiStreamUpdate {
                        doc_id: doc_id_clone.clone(),
                        thread_id: tid_clone.clone(),
                        event: ev,
                    })
                    .is_err()
                {
                    break;
                }
            }
            child_handle.abort();
        });
        self.ai_stream_tasks.insert(thread_id, relay);
    }

    fn handle_ai_stream_event(&mut self, doc_id: &str, thread_id: &str, event: AgyStreamEvent) {
        let Some(list) = self.state.ai_threads.get_mut(doc_id) else {
            return;
        };
        let Some(thread) = list.iter_mut().find(|t| t.id == thread_id) else {
            return;
        };
        match event {
            AgyStreamEvent::Init {
                conversation_id,
                model,
            } => {
                if !conversation_id.is_empty() {
                    thread.conversation_id = Some(conversation_id);
                }
                if model.is_some() && thread.model.is_none() {
                    thread.model = model;
                }
            }
            AgyStreamEvent::TextDelta(delta) => {
                thread.streaming_buffer.push_str(&delta);
            }
            AgyStreamEvent::Done {
                conversation_id,
                response,
            } => {
                if let Some(cid) = conversation_id {
                    thread.conversation_id = Some(cid);
                }
                let answer = if !response.trim().is_empty() {
                    response
                } else {
                    std::mem::take(&mut thread.streaming_buffer)
                };
                let question = thread.pending_question.take().unwrap_or_default();
                thread.turns.push(AiTurn {
                    question,
                    answer,
                    timestamp: Utc::now(),
                });
                thread.streaming_buffer.clear();
                thread.running = false;
                thread.error = None;
                thread.updated_at = Utc::now();
                self.ai_stream_tasks.remove(thread_id);
                let _ = self.state.save(&self.paths.state_file);
            }
            AgyStreamEvent::Error(err) => {
                thread.running = false;
                thread.error = Some(err);
                self.ai_stream_tasks.remove(thread_id);
            }
        }
    }

    fn dispatch_sheet_batch(&mut self, file_id: String, mut snapshot: SheetPendingBatch) {
        if self.offline {
            self.toast_warning("Offline mode — cannot save to Google Sheets");
            if let ActiveView::Sheet(sheet) = &mut self.active_view {
                if sheet.file.id == file_id {
                    sheet.pending_batch.merge_from(snapshot);
                }
            }
            return;
        }
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let reload_needed = snapshot.needs_reload();
        let (values, structs) = snapshot.to_api_payload();
        if values.is_empty() && structs.is_empty() {
            return;
        }

        if let ActiveView::Sheet(sheet) = &mut self.active_view {
            if sheet.file.id == file_id {
                sheet.saving = true;
                sheet.last_edit_at = None;
            }
        }

        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            if !structs.is_empty() {
                if let Err(err) = clients.sheets.batch_update(&file_id, structs).await {
                    let _ = tx.send(BgEvent::SheetBatchFailed {
                        file_id,
                        batch: Box::new(snapshot),
                        error: format!("Sheet structural save: {err:#}"),
                    });
                    return;
                }
                // Clear already-succeeded structural requests so a subsequent `values_batch_update`
                // failure + retry will NOT double-execute `insertDimension`/`deleteDimension`/`addSheet`!
                snapshot.struct_requests.clear();
            }
            if !values.is_empty() {
                if let Err(err) = clients.sheets.values_batch_update(&file_id, values).await {
                    let _ = tx.send(BgEvent::SheetBatchFailed {
                        file_id,
                        batch: Box::new(snapshot),
                        error: format!("Sheet values save: {err:#}"),
                    });
                    return;
                }
            }
            let _ = tx.send(BgEvent::SheetSaved {
                file_id,
                reload_needed,
            });
        });
    }

    fn spawn_flush_active_sheet(&mut self) {
        let (file_id, snapshot) = match &mut self.active_view {
            ActiveView::Sheet(sheet) => {
                if sheet.saving || sheet.failed_batch.is_some() || sheet.pending_batch.is_empty() {
                    return;
                }
                (sheet.file.id.clone(), sheet.pending_batch.take_all())
            }
            _ => return,
        };
        self.dispatch_sheet_batch(file_id, snapshot);
    }

    fn retry_failed_sheet_flush(&mut self) {
        let (file_id, mut batch) = match &mut self.active_view {
            ActiveView::Sheet(sheet) => {
                if sheet.saving {
                    return;
                }
                let Some((failed, _)) = sheet.failed_batch.take() else {
                    return;
                };
                (sheet.file.id.clone(), failed)
            }
            _ => return,
        };
        if let ActiveView::Sheet(sheet) = &mut self.active_view {
            if !sheet.pending_batch.is_empty() {
                batch.merge_from(sheet.pending_batch.take_all());
            }
        }
        self.toast_info("Retrying failed sheet save...");
        self.dispatch_sheet_batch(file_id, batch);
    }

    fn open_sharing_modal(&mut self, file: DriveFile) {
        let file_id = file.id.clone();
        self.sharing_modal.open_for(file);
        if self.offline {
            self.sharing_modal.set_permissions(Vec::new());
            self.toast_warning("Offline mode — sharing permissions require network");
            return;
        }
        self.spawn_fetch_permissions(file_id);
    }

    fn spawn_fetch_permissions(&mut self, file_id: String) {
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients.drive.list_permissions(&file_id).await {
                Ok(permissions) => {
                    let _ = tx.send(BgEvent::PermissionsLoaded {
                        file_id,
                        permissions,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Permissions failed: {err:#}")));
                }
            }
        });
    }

    fn apply_sharing_action(&mut self, action: SharingAction) {
        match action {
            SharingAction::None | SharingAction::Close | SharingAction::RequestDiscard => {}
            SharingAction::Refresh(file_id) => {
                self.spawn_fetch_permissions(file_id);
            }
            SharingAction::CopyLink(url) => {
                let _ = copy_to_clipboard(&url);
                self.toast_success("Copied share link to clipboard (OSC 52)");
            }
            SharingAction::AddCollaborators {
                file_id,
                emails,
                role,
                notify,
            } => {
                let Some(clients) = self.clients.clone() else {
                    return;
                };
                let tx = self.bg_tx.clone();
                self.in_flight += 1;
                tokio::spawn(async move {
                    let mut ok_count = 0usize;
                    let mut last_err = None;
                    for email in &emails {
                        match clients
                            .drive
                            .create_permission(&file_id, "user", &role, Some(email), notify)
                            .await
                        {
                            Ok(_) => ok_count += 1,
                            Err(err) => last_err = Some(format!("{email}: {err:#}")),
                        }
                    }
                    if let Some(err) = last_err {
                        if ok_count > 0 {
                            let _ = tx.send(BgEvent::PermissionMutated {
                                file_id,
                                message: format!(
                                    "Shared with {ok_count}/{}; error: {err}",
                                    emails.len()
                                ),
                            });
                        } else {
                            let _ = tx.send(BgEvent::ApiError(format!("Share failed: {err}")));
                        }
                    } else {
                        let msg = if emails.len() == 1 {
                            format!("Shared with {} as {role}", emails[0])
                        } else {
                            format!("Shared with {} people as {role}", emails.len())
                        };
                        let _ = tx.send(BgEvent::PermissionMutated {
                            file_id,
                            message: msg,
                        });
                    }
                });
            }
            SharingAction::UpdateRole {
                file_id,
                permission_id,
                new_role,
            } => {
                let Some(clients) = self.clients.clone() else {
                    return;
                };
                let tx = self.bg_tx.clone();
                self.in_flight += 1;
                tokio::spawn(async move {
                    match clients
                        .drive
                        .update_permission(&file_id, &permission_id, &new_role)
                        .await
                    {
                        Ok(_) => {
                            let _ = tx.send(BgEvent::PermissionMutated {
                                file_id,
                                message: format!("Updated collaborator role to {new_role}"),
                            });
                        }
                        Err(err) => {
                            let _ =
                                tx.send(BgEvent::ApiError(format!("Role update failed: {err:#}")));
                        }
                    }
                });
            }
            SharingAction::RemovePermission {
                file_id,
                permission_id,
            } => {
                let Some(clients) = self.clients.clone() else {
                    return;
                };
                let tx = self.bg_tx.clone();
                self.in_flight += 1;
                tokio::spawn(async move {
                    match clients
                        .drive
                        .delete_permission(&file_id, &permission_id)
                        .await
                    {
                        Ok(()) => {
                            let _ = tx.send(BgEvent::PermissionMutated {
                                file_id,
                                message: "Removed collaborator".to_string(),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(BgEvent::ApiError(format!("Remove failed: {err:#}")));
                        }
                    }
                });
            }
            SharingAction::SetGeneralAccess {
                file_id,
                existing_id,
                existing_type,
                new_role,
                allow_file_discovery,
            } => {
                let Some(clients) = self.clients.clone() else {
                    return;
                };
                let tx = self.bg_tx.clone();
                self.in_flight += 1;
                tokio::spawn(async move {
                    let scope_lbl = if existing_type.as_deref() == Some("domain") {
                        "Domain"
                    } else {
                        "Anyone"
                    };
                    let res = match (existing_id, new_role) {
                        (Some(pid), Some(role)) => clients
                            .drive
                            .update_permission_with_options(
                                &file_id,
                                &pid,
                                &role,
                                allow_file_discovery,
                            )
                            .await
                            .map(|_| format!("General access: {scope_lbl} ({role})")),
                        (None, Some(role)) => clients
                            .drive
                            .create_permission_with_options(
                                &file_id,
                                "anyone",
                                &role,
                                None,
                                None,
                                allow_file_discovery,
                                false,
                            )
                            .await
                            .map(|_| format!("General access: Anyone ({role})")),
                        (Some(pid), None) => clients
                            .drive
                            .delete_permission(&file_id, &pid)
                            .await
                            .map(|()| "General access: Restricted".to_string()),
                        (None, None) => Ok("General access: Restricted".to_string()),
                    };
                    match res {
                        Ok(message) => {
                            let _ = tx.send(BgEvent::PermissionMutated { file_id, message });
                        }
                        Err(err) => {
                            let _ = tx
                                .send(BgEvent::ApiError(format!("General access failed: {err:#}")));
                        }
                    }
                });
            }
            SharingAction::ToggleFileDiscovery {
                file_id,
                permission_id,
                role,
                allow_file_discovery,
            } => {
                let Some(clients) = self.clients.clone() else {
                    return;
                };
                let tx = self.bg_tx.clone();
                self.in_flight += 1;
                tokio::spawn(async move {
                    match clients
                        .drive
                        .update_permission_with_options(
                            &file_id,
                            &permission_id,
                            &role,
                            Some(allow_file_discovery),
                        )
                        .await
                    {
                        Ok(_) => {
                            let state_lbl = if allow_file_discovery {
                                "enabled"
                            } else {
                                "disabled"
                            };
                            let _ = tx.send(BgEvent::PermissionMutated {
                                file_id,
                                message: format!("File discovery {state_lbl}"),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(BgEvent::ApiError(format!(
                                "Discovery toggle failed: {err:#}"
                            )));
                        }
                    }
                });
            }
        }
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

/// Detect a pasted Google Docs/Sheets URL or bare Drive file ID (25+ chars, no spaces)
/// entered in the Dashboard `/` search bar so pressing Enter opens it directly.
fn detect_pasted_workspace_target(raw: &str) -> Option<LaunchTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return parse_workspace_target(trimmed);
    }
    if trimmed.len() >= 25
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && trimmed.chars().any(|c| c.is_ascii_digit())
    {
        return parse_workspace_target(trimmed);
    }
    None
}

fn synthetic_drive_file(id: &str, name: &str, kind: FileKind) -> DriveFile {
    DriveFile {
        id: id.to_string(),
        name: if name.is_empty() {
            id.to_string()
        } else {
            name.to_string()
        },
        mime_type: match kind {
            FileKind::Doc => MIME_GOOGLE_DOC.to_string(),
            FileKind::Sheet => MIME_GOOGLE_SHEET.to_string(),
        },
        kind,
        modified_time: None,
        viewed_by_me_time: None,
        shared_with_me_time: None,
        created_time: None,
        starred: false,
        shared: false,
        owned_by_me: true,
        owners: vec![],
        last_modifying_user: None,
        web_view_link: None,
        parents: vec![],
        capabilities: DriveCapabilities {
            can_edit: true,
            can_comment: true,
            can_share: true,
            can_rename: true,
            can_trash: true,
        },
    }
}

fn dashboard_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Dashboard Navigation",
            vec![
                HelpEntry::new("j / k / ↑ / ↓", "Move selection down / up"),
                HelpEntry::new("J / K", "Jump to next / previous triage section"),
                HelpEntry::new(
                    "u / d / PgUp / PgDn",
                    "Page up / down (C-u/d also supported)",
                ),
                HelpEntry::new("gg / Home / G / End", "Jump to top / bottom"),
                HelpEntry::new("1-4 / Tab / h / l", "Switch triage tabs"),
                HelpEntry::new("T", "Cycle type filter (All → Docs → Sheets)"),
                HelpEntry::new("↵", "Open file in gdocs-dash or collapse/expand section"),
                HelpEntry::new("C-↵", "Convert pane into true single-file mode"),
                HelpEntry::new("S-↵", "Open in new kmux tab & mark read"),
                HelpEntry::new("O", "Open Link Picker for selected file & cached links"),
                HelpEntry::new("q / Q", "✦ Launch agy with selected file (split / new tab)"),
                HelpEntry::new("I", "Open selected Google Doc in external editor"),
            ],
        ),
        HelpSection::new(
            "Triage, Marks & Actions",
            vec![
                HelpEntry::new(
                    "/",
                    "Live local filter + Drive search / paste Doc or Sheet URL",
                ),
                HelpEntry::new(
                    "x / C-x / X",
                    "Mark & advance / toggle mark all / clear marks",
                ),
                HelpEntry::new("m", "Toggle read / unread (batch-capable)"),
                HelpEntry::new("*", "Toggle Star via Drive API (batch-capable)"),
                HelpEntry::new(
                    "z",
                    "Snooze (1-6, z=∞, u=wake) or quick-unsnooze (batch-capable)",
                ),
                HelpEntry::new(
                    "n / N",
                    "Create new Google Doc (w/ Markdown) / Google Sheet",
                ),
                HelpEntry::new("p", "Sharing & Permissions modal"),
                HelpEntry::new(
                    "B / y / Y",
                    "Open in browser / Copy URL / Copy Markdown [Title](url)",
                ),
                HelpEntry::new("R / r", "Refresh files & comments"),
                HelpEntry::new("L", "Open Google OAuth login wizard"),
                HelpEntry::new("Esc", "Clear marks → clear search → Exit / Restart (Esc→r)"),
                HelpEntry::new("?", "Toggle Help"),
            ],
        ),
    ]
}

fn doc_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Google Docs Vim Navigation",
            vec![
                HelpEntry::new(
                    "h / j / k / l",
                    "Character block cursor movement (skips chrome)",
                ),
                HelpEntry::new("w / b / e, W / B / E", "Cross-line word / WORD motions"),
                HelpEntry::new(
                    "0 / ^ / $ / %",
                    "Line start, non-blank, end, matching bracket",
                ),
                HelpEntry::new("{ / } / - / +", "Paragraph jumps & line non-blank moves"),
                HelpEntry::new("f<ch> / ; / ,", "Find character on line & repeat"),
                HelpEntry::new(
                    "H / L",
                    "Horizontal pan ±8 cols (in Comments: thread top/bot)",
                ),
                HelpEntry::new("u / d / C-u / C-d", "Half-page scroll (0.5× viewport)"),
                HelpEntry::new(
                    "C-b/f / PgUp/Dn / Space",
                    "Full-page scroll (0.8× viewport)",
                ),
                HelpEntry::new("gg / Home / G / End", "Jump to top / bottom"),
                HelpEntry::new(
                    "v / V / o / y",
                    "Char/Line Visual, swap ends, clean paragraph yank",
                ),
                HelpEntry::new(
                    "/ / n / N / * / #",
                    "Live incremental search & whole-word under cursor",
                ),
                HelpEntry::new(
                    "[ / ] / < / >",
                    "Adjust prose width (±8 cols) / switch doc sub-tabs",
                ),
                HelpEntry::new("o / t", "Tabs & Outline modal / Fold heading (or comment)"),
                HelpEntry::new("O / Y / C-s / R", "Links / Copy Markdown / Star / Refresh"),
                HelpEntry::new(
                    "P / ↵ (on image)",
                    "Full-screen pixel-cropped Zoom Image Viewer",
                ),
                HelpEntry::new(
                    "z / p / S-↵",
                    "Snooze / Sharing modal / Pop out to new kmux tab",
                ),
            ],
        ),
        HelpSection::new(
            "Comments & Review",
            vec![
                HelpEntry::new("Tab / S-Tab", "Cycle Doc (split) → Comments → Doc (full)"),
                HelpEntry::new(
                    "J / K",
                    "Select next / prev comment thread from either column",
                ),
                HelpEntry::new(
                    "C",
                    "Comment Filter & Sort modal (Open/Resolved/For you/Tabs/Sugg)",
                ),
                HelpEntry::new(
                    "c",
                    "New comment (Visual quote / paragraph quote / doc-level)",
                ),
                HelpEntry::new(
                    "r / i / D / X",
                    "Reply (or ✦ AI follow-up) / Edit own / Resolve / Delete",
                ),
                HelpEntry::new(
                    "q / Q / w / W",
                    "✦ Ask AI inline / Cycle ✦ AI threads / Resume CLI split·tab",
                ),
                HelpEntry::new(
                    "n / p / e / E",
                    "Step messages & expand/collapse long messages (Comments)",
                ),
                HelpEntry::new(
                    "t / T / ↵",
                    "Fold thread / fold all / jump to anchor & focus Doc",
                ),
                HelpEntry::new(
                    "Esc",
                    "Back to Dashboard (or Exit / Restart in single-file mode)",
                ),
            ],
        ),
        HelpSection::new(
            "In-TUI WYSIWYG Vim Editor & External Editor",
            vec![
                HelpEntry::new(
                    "M / i / I",
                    "Edit Normal / Insert (carries Visual) / External editor",
                ),
                HelpEntry::new(
                    "Esc / C-q",
                    "Stay in Edit-Normal / Discard session & return to Viewing",
                ),
                HelpEntry::new(
                    "d/c/y/>/< + count/obj",
                    "Composable operators with 1..9999 counts & iw/iW/ip/i\"/i(",
                ),
                HelpEntry::new(
                    "C-b / C-i / C-` / C-k",
                    "Toggle Bold / Italic / Code / 2-field Link (Insert & Visual)",
                ),
                HelpEntry::new(
                    "**b** *i* `c` ~~s~~ [l](u)",
                    "Inline & block Markdown auto-triggers (1 u reverts literal)",
                ),
                HelpEntry::new(
                    "t (in/out table or Visual)",
                    "1-key Table Menu / Insert Table / Merge Visual cell range",
                ),
                HelpEntry::new(
                    "u / C-r / C-↵ / C-x",
                    "Burst Undo / Redo / Save or Retry / Discard failed batch",
                ),
            ],
        ),
    ]
}

fn sheet_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Google Sheets Navigation",
            vec![
                HelpEntry::new(
                    "[count] h / j / k / l",
                    "Move active cell (merge-aware, skips hidden rows/cols)",
                ),
                HelpEntry::new(
                    "w / b / { / }",
                    "Excel block jumps (next/prev populated edge)",
                ),
                HelpEntry::new(
                    "0 / ^ / $ / gg / [n]G",
                    "Row start, first non-empty, row end, top, bottom/row N",
                ),
                HelpEntry::new(
                    "u / d / C-u / C-d",
                    "Viewport half-page scroll (C-b/f / PgUp/Dn full page)",
                ),
                HelpEntry::new(":", "Go-To prompt (:C34, :A1:D10 visual, :'Tab'!B2, :42)"),
                HelpEntry::new(
                    "o / < / > / gt / gT",
                    "Searchable Tabs modal (add/rename/delete) & tab switch",
                ),
                HelpEntry::new(
                    "W / | / =",
                    "Toggle multi-line wrap (4 lines) / dividers / raw formulas",
                ),
                HelpEntry::new(
                    "[ / ]",
                    "Narrow / widen active col ±4 (Comments: resize split)",
                ),
                HelpEntry::new(
                    "/ / n / N",
                    "Live incremental search (cells + notes) & jump matches",
                ),
                HelpEntry::new(
                    "v",
                    "Visual range selection (live Count/Sum/Avg/Min/Max stats)",
                ),
                HelpEntry::new(
                    "O / B / y / Y / R",
                    "Links / Browser / Yank TSV / Cell deep-link / Refresh",
                ),
                HelpEntry::new(
                    "p / z / C-s / S-↵",
                    "Share / Snooze / Star (Viewing) / Pop out to new kmux tab",
                ),
            ],
        ),
        HelpSection::new(
            "WYSIWYG Editing, Structure & External Editor",
            vec![
                HelpEntry::new(
                    "M / I",
                    "Toggle Viewing ↔ Editing / External editor TSV bulk edit",
                ),
                HelpEntry::new(
                    "↵ / i / a / I / s / F2",
                    "Cell-anchored editor (↵ toggles Checkbox / opens Dropdown)",
                ),
                HelpEntry::new(
                    "S-↵ / Tab / Esc / C-c",
                    "Newline / Save+Right / Save+Stay / Cancel edit cleanly",
                ),
                HelpEntry::new(
                    "b / C-i / C-k",
                    "Format menu (bold/italic/strike/align/fills) / Italic / Link",
                ),
                HelpEntry::new(
                    "t",
                    "Table menu (rows/cols, merge/unmerge, sort asc/desc, freeze)",
                ),
                HelpEntry::new("N", "Multi-line Cell Note editor (C-↵ save)"),
                HelpEntry::new(
                    "y / p / d / x",
                    "Yank TSV / Paste (A1 formula shift) / Cut / Clear",
                ),
                HelpEntry::new(
                    "u / C-r / C-↵ / C-q",
                    "Undo / Redo / Save or Retry / Discard session or failed batch",
                ),
            ],
        ),
        HelpSection::new(
            "Comments Sidebar",
            vec![
                HelpEntry::new("Tab / S-Tab", "Cycle Grid (split) → Comments → Grid (full)"),
                HelpEntry::new(
                    "J / K",
                    "Select next / prev comment thread from either column",
                ),
                HelpEntry::new(
                    "C / c",
                    "Comment Filter & Sort modal / New comment (cell quote)",
                ),
                HelpEntry::new(
                    "r / i / D / X",
                    "Reply (or ✦ AI follow-up) / Edit own / Resolve / Delete",
                ),
                HelpEntry::new(
                    "q / Q / w / W",
                    "✦ Ask AI inline / Cycle ✦ AI threads / Resume CLI split·tab",
                ),
                HelpEntry::new(
                    "n / p / e / E / t / T",
                    "Step messages, expand long messages, fold thread / all",
                ),
                HelpEntry::new(
                    "↵ / Esc",
                    "Jump to anchored cell & focus Grid / Back (or Exit)",
                ),
            ],
        ),
    ]
}
