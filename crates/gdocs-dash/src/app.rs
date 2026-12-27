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
    open_url, ExitAction, ExitModal, HelpEntry, HelpModal, HelpSection, LinkPickerAction,
    LinkPickerModal, OpenUrlStatus, EXIT_CODE_RESTART,
};
use dash_ui::terminal::{
    clear_terminal_badges_on_quit, clear_terminal_badges_on_restart, copy_to_clipboard,
    delete_kitty_images, emit_osc8_overlay_with_cursor, restore_terminal, set_pin_icon,
    set_window_title, HyperlinkRegistry,
};
use dash_ui::theme::{self, ThemeMode, ThemeWatcher};
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Borders, Widget};
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};

use crate::api::docs::DocsClient;
use crate::api::drive::DriveClient;
use crate::api::sheets::SheetsClient;
use crate::cache::GdocsCache;
use crate::cli::{parse_workspace_target, LaunchTarget, TargetHint};
use crate::config::{AppPaths, Config};
use crate::docs::ast::ParsedDocument;
use crate::model::doc::GoogleDocument;
use crate::model::sheet::{GoogleSpreadsheet, GridData};
use crate::model::{
    DashboardTab, DriveAbout, DriveCapabilities, DriveComment, DriveFile, DriveUser, FileKind,
    TypeFilter, MIME_GOOGLE_DOC, MIME_GOOGLE_SHEET,
};
use crate::sheets::grid::{WorkbookState, SHEET_CHUNK_ROWS};
use crate::state::{AppState, SheetCursorMemory};
use crate::ui::comments::{CommentComposerModal, CommentModalAction, CommentModalKind};
use crate::ui::dashboard::{build_triage_rows, render_dashboard, DashboardRow, DashboardView};
use crate::ui::doc_page::{
    render_doc_page, DocPageState, DocPaneMode, DocVisualMode, OutlineModalAction,
};
use crate::ui::login::{AuthSessionStatus, LoginModal, LoginModalAction, LoginStep};
use crate::ui::modals::{CreateFileModal, CreateModalAction, SnoozeModal, SnoozeModalAction};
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
    FileCreated(DriveFile),
    DirectFileLoaded {
        res: Result<DriveFile, String>,
        gid: Option<i64>,
    },
    DocLoaded {
        file: DriveFile,
        doc: Box<GoogleDocument>,
        raw_bytes: Vec<u8>,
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
        data: GridData,
    },
    CommentMutated {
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

    // Dashboard state
    rows: Vec<DashboardRow>,
    cursor: usize,
    scroll: usize,
    search_active: bool,
    search_input: ViInput,
    active_search_query: Option<String>,
    hydrated_comment_ids: HashSet<String>,
    pending_g_chord: bool,

    // In-page search bar (shared by DocPage & SheetPage)
    page_search_active: bool,
    page_search_input: ViInput,

    // Modals & chrome
    create_modal: CreateFileModal,
    snooze_modal: SnoozeModal,
    comment_modal: CommentComposerModal,
    link_picker: LinkPickerModal,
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
        let clients = if offline {
            None
        } else {
            Self::try_build_clients(&config, &paths).ok()
        };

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
            page_search_active: false,
            page_search_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Search in document / sheet..."),
            create_modal: CreateFileModal::default(),
            snooze_modal: SnoozeModal::default(),
            comment_modal: CommentComposerModal::default(),
            link_picker: LinkPickerModal::default(),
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

    fn persist_on_exit(&mut self) {
        self.save_active_page_cursor();
        let _ = self.state.save(&self.paths.state_file);
        let _ = self.cache.save_metadata();
    }

    fn save_active_page_cursor(&mut self) {
        match &self.active_view {
            ActiveView::Doc(doc) => {
                self.state
                    .doc_cursors
                    .insert(doc.file.id.clone(), doc.cursor_line);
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
            self.rebuild_dashboard_rows();
            return;
        }

        if let Some(clients) = self.clients.clone() {
            let tx = self.bg_tx.clone();
            tokio::spawn(async move {
                let res = clients.drive.about().await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(BgEvent::AboutLoaded(res));
            });
        }
        self.refresh_active_list();
    }

    fn open_launch_target(&mut self, target: LaunchTarget) {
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
            self.in_flight += 1;
            tokio::spawn(async move {
                let res = clients
                    .drive
                    .get_file(&file_id)
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(BgEvent::DirectFileLoaded { res, gid });
            });
        }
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

        if !self.offline
            && !self.poll_interval.is_zero()
            && self.focus.is_focused
            && self.clients.is_some()
            && self.last_poll.elapsed() >= self.poll_interval
        {
            self.last_poll = Instant::now();
            self.spawn_changes_poll();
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
        if self.offline {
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

    fn open_file(&mut self, file: DriveFile, gid: Option<i64>) {
        self.save_active_page_cursor();
        self.state.record_opened(&file.id);
        let _ = self.state.save(&self.paths.state_file);

        match file.kind {
            FileKind::Doc => {
                // Fast cached open if present
                if let Some(bytes) = self.cache.read_doc_json(&file.id) {
                    if let Ok(doc) = serde_json::from_slice::<GoogleDocument>(&bytes) {
                        self.open_doc_with_payload(file.clone(), doc);
                    }
                } else if self.offline {
                    self.toast_warning(format!("Doc \"{}\" is not cached offline", file.name));
                    return;
                }
                if !self.offline {
                    self.spawn_fetch_doc(file);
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
        let parsed = ParsedDocument::from_google_doc(&doc);
        let comments = self
            .cache
            .get_comments(&file.id)
            .map(|c| c.to_vec())
            .unwrap_or_default();
        let initial_line = self.state.doc_cursors.get(&file.id).copied().unwrap_or(0);
        let mut page = DocPageState::new(
            file,
            parsed,
            comments,
            self.config.show_inline_suggestions,
            initial_line,
        );
        let me = self.current_user().cloned();
        page.recompute_comment_views(me.as_ref());
        self.help_modal = HelpModal::new(doc_help_sections());
        self.active_view = ActiveView::Doc(Box::new(page));
    }

    fn open_sheet_with_payload(
        &mut self,
        file: DriveFile,
        ss: GoogleSpreadsheet,
        gid: Option<i64>,
    ) {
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

    fn spawn_fetch_doc(&mut self, file: DriveFile) {
        let Some(clients) = self.clients.clone() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let file_id = file.id.clone();
        let comment_file_id = file.id.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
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
                .get_spreadsheet_initial(&file_id, SHEET_CHUNK_ROWS)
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
        let max_cols = grid.total_cols.clamp(1, 52);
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
                        data,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgEvent::ApiError(format!("Sheet chunk error: {err:#}")));
                }
            }
        });
    }

    fn return_to_dashboard(&mut self) {
        self.save_active_page_cursor();
        let _ = self.state.save(&self.paths.state_file);
        self.page_search_active = false;
        self.help_modal = HelpModal::new(dashboard_help_sections());
        self.active_view = ActiveView::Dashboard;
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
                self.open_file(file, None);
            }
            BgEvent::DirectFileLoaded { res: Ok(file), gid } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.cache.upsert_file(file.clone());
                self.open_file(file, gid);
            }
            BgEvent::DirectFileLoaded { res: Err(err), .. } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_error(format!("Open failed: {err}"));
            }
            BgEvent::DocLoaded {
                file,
                doc,
                raw_bytes,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let _ = self.cache.write_doc_json(&file.id, &raw_bytes);
                let file_id = file.id.clone();
                self.open_doc_with_payload(file, *doc);
                self.spawn_fetch_file_comments(file_id);
            }
            BgEvent::SheetLoaded {
                file,
                sheet,
                raw_bytes,
                gid,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let _ = self.cache.write_sheet_json(&file.id, &raw_bytes);
                self.open_sheet_with_payload(file, *sheet, gid);
            }
            BgEvent::SheetChunkLoaded {
                spreadsheet_id,
                sheet_id,
                data,
            } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                let me = self.current_user().cloned();
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.workbook.spreadsheet_id == spreadsheet_id {
                        sheet.chunk_in_flight = false;
                        if let Some(grid) = sheet
                            .workbook
                            .sheets
                            .iter_mut()
                            .find(|g| g.sheet_id == sheet_id)
                        {
                            grid.apply_grid_data(&data);
                        }
                        sheet.recompute_comment_views(me.as_ref());
                    }
                }
            }
            BgEvent::CommentMutated { file_id, message } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.toast_success(message);
                self.spawn_fetch_file_comments(file_id);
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
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.chunk_in_flight = false;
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
        }
    }

    fn handle_paste(&mut self, pasted: &str) {
        if self.login_modal.open {
            let action = self.login_modal.handle_paste(pasted);
            self.apply_login_action(action);
        } else if self.comment_modal.open {
            self.comment_modal.input.insert_str(pasted);
        } else if self.search_active {
            self.search_input.insert_str(pasted.trim());
        } else if self.page_search_active {
            self.page_search_input.insert_str(pasted.trim());
        } else if self.create_modal.open {
            self.create_modal.title_input.insert_str(pasted.trim());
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
            || self.link_picker.open
            || self.help_modal.open
            || self.exit_modal.open
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<AppExit> {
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

        if self.link_picker.open {
            match self.link_picker.handle_key(key) {
                LinkPickerAction::Open(url) => self.follow_link_or_cross_open(&url),
                LinkPickerAction::Copy(url) => {
                    let _ = copy_to_clipboard(&url);
                    self.toast_success("Copied URL to clipboard");
                }
                LinkPickerAction::Close | LinkPickerAction::None => {}
            }
            return None;
        }

        if self.comment_modal.open {
            if let CommentModalAction::Submit { kind, content } = self.comment_modal.handle_key(key)
            {
                self.submit_comment_mutation(kind, content);
            }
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

        if !self.search_active && !self.page_search_active && key.code == KeyCode::Char('?') {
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
                self.toast_info(format!(
                    "Cross-opening Workspace file `{}`...",
                    target.file_id
                ));
                self.open_launch_target(target);
                return;
            }
        }
        self.open_in_browser(url);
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
        // Handle Tabs & Outline modal first
        let outline_open = matches!(&self.active_view, ActiveView::Doc(d) if d.outline_modal.open);
        if outline_open {
            let me = self.current_user().cloned();
            if let ActiveView::Doc(doc) = &mut self.active_view {
                match doc.outline_modal.handle_key(key) {
                    OutlineModalAction::SelectTab(idx) => doc.switch_tab(idx, me.as_ref()),
                    OutlineModalAction::JumpHeading(b_idx) => doc.jump_to_block(b_idx),
                    OutlineModalAction::Close | OutlineModalAction::None => {}
                }
            }
            return;
        }

        // Handle in-doc search input
        if self.page_search_active {
            if key.code == KeyCode::Esc && self.page_search_input.mode() == ViMode::Normal {
                self.page_search_active = false;
                return;
            }
            if key.code == KeyCode::Enter {
                let q = self.page_search_input.text().trim().to_string();
                self.page_search_active = false;
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let count = doc.run_search(&q, true);
                    self.toast_info(format!("Found {count} matches"));
                }
                return;
            }
            match self.page_search_input.handle_key(key) {
                ViAction::Submit => {
                    let q = self.page_search_input.text().trim().to_string();
                    self.page_search_active = false;
                    if let ActiveView::Doc(doc) = &mut self.active_view {
                        let count = doc.run_search(&q, true);
                        self.toast_info(format!("Found {count} matches"));
                    }
                }
                ViAction::Escape => self.page_search_active = false,
                _ => {}
            }
            return;
        }

        // `g` chords: `gg`, `gt`, `gT`
        if self.pending_g_chord {
            self.pending_g_chord = false;
            let me = self.current_user().cloned();
            if let ActiveView::Doc(doc) = &mut self.active_view {
                match key.code {
                    KeyCode::Char('g') => {
                        doc.cursor_line = 0;
                        doc.sync_comment_to_cursor();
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

        let me = self.current_user().cloned();
        let in_comments = matches!(
            &self.active_view,
            ActiveView::Doc(d) if d.pane_mode == DocPaneMode::CommentsSplit
        );

        match key.code {
            KeyCode::Char('q') => {
                self.return_to_dashboard();
            }
            KeyCode::Esc => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.visual != DocVisualMode::None {
                        doc.visual = DocVisualMode::None;
                    } else if doc.search_query.is_some() {
                        doc.search_query = None;
                        doc.search_matches.clear();
                    } else {
                        self.return_to_dashboard();
                    }
                }
            }
            KeyCode::Tab => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.user_overrode_pane = true;
                    doc.pane_mode = doc.pane_mode.next();
                }
            }
            KeyCode::BackTab => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.user_overrode_pane = true;
                    doc.pane_mode = doc.pane_mode.prev();
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        if !doc.displayed_comments.is_empty() {
                            doc.comment_cursor =
                                (doc.comment_cursor + 1).min(doc.displayed_comments.len() - 1);
                            doc.sync_cursor_to_comment();
                        }
                    } else if !doc.rendered.lines.is_empty() {
                        doc.cursor_line = (doc.cursor_line + 1).min(doc.rendered.lines.len() - 1);
                        doc.sync_comment_to_cursor();
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if in_comments {
                        doc.comment_cursor = doc.comment_cursor.saturating_sub(1);
                        doc.sync_cursor_to_comment();
                    } else {
                        doc.cursor_line = doc.cursor_line.saturating_sub(1);
                        doc.sync_comment_to_cursor();
                    }
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if !in_comments {
                        doc.cursor_col = doc.cursor_col.saturating_sub(1);
                    }
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if !in_comments {
                        let line_len = doc
                            .rendered
                            .lines
                            .get(doc.cursor_line)
                            .map(|l| l.plain_text.chars().count())
                            .unwrap_or(0);
                        doc.cursor_col = (doc.cursor_col + 1).min(line_len.saturating_sub(1));
                    }
                }
            }
            KeyCode::Char('0') | KeyCode::Home => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.cursor_col = 0;
                }
            }
            KeyCode::Char('$') | KeyCode::End => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let line_len = doc
                        .rendered
                        .lines
                        .get(doc.cursor_line)
                        .map(|l| l.plain_text.chars().count())
                        .unwrap_or(0);
                    doc.cursor_col = line_len.saturating_sub(1);
                }
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.cursor_line =
                        (doc.cursor_line + 15).min(doc.rendered.lines.len().saturating_sub(1));
                    doc.sync_comment_to_cursor();
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.cursor_line = doc.cursor_line.saturating_sub(15);
                    doc.sync_comment_to_cursor();
                }
            }
            KeyCode::Char('g') => {
                self.pending_g_chord = true;
            }
            KeyCode::Char('G') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.cursor_line = doc.rendered.lines.len().saturating_sub(1);
                    doc.sync_comment_to_cursor();
                }
            }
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
            KeyCode::Char('t') if !in_comments => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if !doc.toggle_fold_at_cursor(me.as_ref()) {
                        self.toast_info("Move to a heading line to fold/unfold (`t`)");
                    }
                }
            }
            KeyCode::Char('o') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let parsed = doc.doc.clone();
                    let active_tab = doc.active_tab;
                    doc.outline_modal.open_for(&parsed, active_tab);
                }
            }
            KeyCode::Char('O') => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    let text = doc.full_plain_text();
                    let links = doc.all_links();
                    self.link_picker.open_from_sources(&text, &links);
                    if self.link_picker.links.is_empty() {
                        self.link_picker.close();
                        self.toast_info("No links found in this document");
                    }
                }
            }
            KeyCode::Char('y') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let txt = doc.selected_or_line_text();
                    doc.visual = DocVisualMode::None;
                    if !txt.is_empty() {
                        let _ = copy_to_clipboard(&txt);
                        self.toast_success("Yanked text to clipboard (OSC 52)");
                    }
                }
            }
            KeyCode::Char('/') => {
                self.page_search_active = true;
                self.page_search_input.clear();
                self.page_search_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('n') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.next_search_match(true);
                }
            }
            KeyCode::Char('N') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.next_search_match(false);
                }
            }
            KeyCode::Char('*') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(word) = doc.word_under_cursor() {
                        let count = doc.run_search(&word, true);
                        self.toast_info(format!("*{word}* — {count} matches"));
                    }
                }
            }
            KeyCode::Char('#') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if let Some(word) = doc.word_under_cursor() {
                        let count = doc.run_search(&word, false);
                        self.toast_info(format!("#{word}# — {count} matches"));
                    }
                }
            }
            KeyCode::Char('c') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    let quote = doc.selected_or_line_text();
                    doc.visual = DocVisualMode::None;
                    let q = if quote.is_empty() { None } else { Some(quote) };
                    self.comment_modal.open_new(q);
                }
            }
            KeyCode::Char('C') => {
                self.comment_modal.open_new(None);
            }
            KeyCode::Char('r') if in_comments => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    if let Some(c) = doc.selected_comment() {
                        self.comment_modal
                            .open_reply(c.id.clone(), c.author.display().to_string());
                    }
                }
            }
            KeyCode::Char('e') if in_comments => {
                if let ActiveView::Doc(doc) = &self.active_view {
                    if let Some(c) = doc.selected_comment() {
                        self.comment_modal.open_edit(c.id.clone(), &c.content);
                    }
                }
            }
            KeyCode::Char('x') if in_comments => {
                let target = if let ActiveView::Doc(doc) = &self.active_view {
                    doc.selected_comment()
                        .cloned()
                        .map(|c| (doc.file.id.clone(), c))
                } else {
                    None
                };
                if let Some((fid, comment)) = target {
                    self.toggle_resolve_selected_comment(fid, comment);
                }
            }
            KeyCode::Char('f') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.comment_filter = doc.comment_filter.cycle();
                    doc.recompute_comment_views(me.as_ref());
                    let label = doc.comment_filter.label();
                    self.toast_info(format!("Comments filter: {label}"));
                }
            }
            KeyCode::Char('S') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.comment_sort = doc.comment_sort.toggle();
                    doc.recompute_comment_views(me.as_ref());
                    let label = doc.comment_sort.label();
                    self.toast_info(format!("Comments sort: {label}"));
                }
            }
            KeyCode::Char('H') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    doc.show_suggestions = !doc.show_suggestions;
                    let shown = doc.show_suggestions;
                    let mut dummy = HyperlinkRegistry::new();
                    doc.re_render(doc.last_render_width, me.as_ref(), &mut dummy);
                    self.toast_info(if shown {
                        "Showing inline suggested edits"
                    } else {
                        "Hiding inline suggested edits"
                    });
                }
            }
            KeyCode::Char('[') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.doc.tabs.len() > 1 {
                        let prev = (doc.active_tab + doc.doc.tabs.len() - 1) % doc.doc.tabs.len();
                        doc.switch_tab(prev, me.as_ref());
                    }
                }
            }
            KeyCode::Char(']') => {
                if let ActiveView::Doc(doc) = &mut self.active_view {
                    if doc.doc.tabs.len() > 1 {
                        let next = (doc.active_tab + 1) % doc.doc.tabs.len();
                        doc.switch_tab(next, me.as_ref());
                    }
                }
            }
            KeyCode::Char('I') => {
                // TODO: External $EDITOR Markdown round-trip deferred by design.
                self.toast_info("External $EDITOR mode is not enabled yet (TODO)");
            }
            _ => {}
        }
    }

    fn handle_sheet_key(&mut self, key: KeyEvent) {
        if self.page_search_active {
            if key.code == KeyCode::Esc && self.page_search_input.mode() == ViMode::Normal {
                self.page_search_active = false;
                return;
            }
            if key.code == KeyCode::Enter {
                let q = self.page_search_input.text().trim().to_string();
                self.page_search_active = false;
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let count = sheet.run_search(&q);
                    self.toast_info(format!("Found {count} matching cells"));
                }
                return;
            }
            match self.page_search_input.handle_key(key) {
                ViAction::Submit => {
                    let q = self.page_search_input.text().trim().to_string();
                    self.page_search_active = false;
                    if let ActiveView::Sheet(sheet) = &mut self.active_view {
                        let count = sheet.run_search(&q);
                        self.toast_info(format!("Found {count} matching cells"));
                    }
                }
                ViAction::Escape => self.page_search_active = false,
                _ => {}
            }
            return;
        }

        let me = self.current_user().cloned();

        if self.pending_g_chord {
            self.pending_g_chord = false;
            if let ActiveView::Sheet(sheet) = &mut self.active_view {
                match key.code {
                    KeyCode::Char('g') => {
                        sheet.cursor_row = 0;
                        return;
                    }
                    KeyCode::Char('t') if sheet.workbook.sheets.len() > 1 => {
                        let next = (sheet.workbook.active_sheet + 1) % sheet.workbook.sheets.len();
                        sheet.switch_sheet(next, me.as_ref());
                        self.maybe_load_active_sheet_chunk();
                        return;
                    }
                    KeyCode::Char('T') if sheet.workbook.sheets.len() > 1 => {
                        let n = sheet.workbook.sheets.len();
                        let prev = (sheet.workbook.active_sheet + n - 1) % n;
                        sheet.switch_sheet(prev, me.as_ref());
                        self.maybe_load_active_sheet_chunk();
                        return;
                    }
                    _ => {}
                }
            }
        }

        let in_comments = matches!(
            &self.active_view,
            ActiveView::Sheet(s) if s.pane_mode == SheetPaneMode::CommentsSplit
        );

        match key.code {
            KeyCode::Char('q') => self.return_to_dashboard(),
            KeyCode::Esc => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.visual_anchor.is_some() {
                        sheet.visual_anchor = None;
                    } else if sheet.search_query.is_some() {
                        sheet.search_query = None;
                        sheet.search_matches.clear();
                    } else {
                        self.return_to_dashboard();
                    }
                }
            }
            KeyCode::Tab => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.user_overrode_pane = true;
                    sheet.pane_mode = sheet.pane_mode.next();
                }
            }
            KeyCode::BackTab => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.user_overrode_pane = true;
                    sheet.pane_mode = sheet.pane_mode.prev();
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if in_comments {
                        if !sheet.displayed_comments.is_empty() {
                            sheet.comment_cursor =
                                (sheet.comment_cursor + 1).min(sheet.displayed_comments.len() - 1);
                            sheet.sync_cursor_to_comment();
                        }
                    } else {
                        sheet.move_cursor(1, 0);
                        self.maybe_load_active_sheet_chunk();
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if in_comments {
                        sheet.comment_cursor = sheet.comment_cursor.saturating_sub(1);
                        sheet.sync_cursor_to_comment();
                    } else {
                        sheet.move_cursor(-1, 0);
                    }
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if !in_comments {
                        sheet.move_cursor(0, -1);
                    }
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if !in_comments {
                        sheet.move_cursor(0, 1);
                    }
                }
            }
            KeyCode::Char('0') | KeyCode::Home => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.cursor_col = 0;
                }
            }
            KeyCode::Char('$') | KeyCode::End => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if let Some(grid) = sheet.workbook.active() {
                        let last_nonempty = grid
                            .rows
                            .get(sheet.cursor_row)
                            .and_then(|row| row.iter().rposition(|c| !c.is_empty()))
                            .unwrap_or(grid.total_cols.saturating_sub(1));
                        sheet.cursor_col = last_nonempty;
                    }
                }
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.move_cursor(15, 0);
                    self.maybe_load_active_sheet_chunk();
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.move_cursor(-15, 0);
                }
            }
            KeyCode::Char('g') => self.pending_g_chord = true,
            KeyCode::Char('G') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if let Some(grid) = sheet.workbook.active() {
                        let last = grid
                            .rows
                            .iter()
                            .rposition(|row| row.iter().any(|c| !c.is_empty()))
                            .unwrap_or(0);
                        sheet.cursor_row = last;
                    }
                }
            }
            KeyCode::Char('v') if !in_comments => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    if sheet.visual_anchor.is_some() {
                        sheet.visual_anchor = None;
                    } else {
                        sheet.visual_anchor = Some((sheet.cursor_row, sheet.cursor_col));
                    }
                }
            }
            KeyCode::Char('W') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.wrap_cells = !sheet.wrap_cells;
                    let wrapped = sheet.wrap_cells;
                    self.toast_info(if wrapped {
                        "Cell wrapping enabled"
                    } else {
                        "Cell wrapping disabled (overflow active)"
                    });
                }
            }
            KeyCode::Char('[') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let n = sheet.workbook.sheets.len();
                    if n > 1 {
                        let prev = (sheet.workbook.active_sheet + n - 1) % n;
                        sheet.switch_sheet(prev, me.as_ref());
                        self.maybe_load_active_sheet_chunk();
                    }
                }
            }
            KeyCode::Char(']') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let n = sheet.workbook.sheets.len();
                    if n > 1 {
                        let next = (sheet.workbook.active_sheet + 1) % n;
                        sheet.switch_sheet(next, me.as_ref());
                        self.maybe_load_active_sheet_chunk();
                    }
                }
            }
            KeyCode::Char('O') => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    let text = sheet.full_plain_text();
                    let links = sheet.all_links();
                    self.link_picker.open_from_sources(&text, &links);
                    if self.link_picker.links.is_empty() {
                        self.link_picker.close();
                        self.toast_info("No links found in this worksheet");
                    }
                }
            }
            KeyCode::Char('y') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let tsv = sheet.selected_tsv_text();
                    sheet.visual_anchor = None;
                    let _ = copy_to_clipboard(&tsv);
                    self.toast_success("Yanked cell/range to clipboard (OSC 52)");
                }
            }
            KeyCode::Char('/') => {
                self.page_search_active = true;
                self.page_search_input.clear();
                self.page_search_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('n') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.next_search_match(true);
                }
            }
            KeyCode::Char('N') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.next_search_match(false);
                }
            }
            KeyCode::Char('c') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    let val = sheet
                        .workbook
                        .active()
                        .map(|g| g.display_value(sheet.cursor_row, sheet.cursor_col))
                        .unwrap_or_default();
                    let q = if val.trim().is_empty() {
                        None
                    } else {
                        Some(val)
                    };
                    self.comment_modal.open_new(q);
                }
            }
            KeyCode::Char('C') => {
                self.comment_modal.open_new(None);
            }
            KeyCode::Char('r') if in_comments => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    if let Some(c) = sheet.selected_comment() {
                        self.comment_modal
                            .open_reply(c.id.clone(), c.author.display().to_string());
                    }
                }
            }
            KeyCode::Char('e') if in_comments => {
                if let ActiveView::Sheet(sheet) = &self.active_view {
                    if let Some(c) = sheet.selected_comment() {
                        self.comment_modal.open_edit(c.id.clone(), &c.content);
                    }
                }
            }
            KeyCode::Char('x') if in_comments => {
                let target = if let ActiveView::Sheet(sheet) = &self.active_view {
                    sheet
                        .selected_comment()
                        .cloned()
                        .map(|c| (sheet.file.id.clone(), c))
                } else {
                    None
                };
                if let Some((fid, comment)) = target {
                    self.toggle_resolve_selected_comment(fid, comment);
                }
            }
            KeyCode::Char('f') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.comment_filter = sheet.comment_filter.cycle();
                    sheet.recompute_comment_views(me.as_ref());
                    let label = sheet.comment_filter.label();
                    self.toast_info(format!("Comments filter: {label}"));
                }
            }
            KeyCode::Char('S') => {
                if let ActiveView::Sheet(sheet) = &mut self.active_view {
                    sheet.comment_sort = sheet.comment_sort.toggle();
                    sheet.recompute_comment_views(me.as_ref());
                    let label = sheet.comment_sort.label();
                    self.toast_info(format!("Comments sort: {label}"));
                }
            }
            KeyCode::Char('I') => {
                // TODO: External $EDITOR TSV bulk edit deferred by design.
                self.toast_info("External $EDITOR mode is not enabled yet (TODO)");
            }
            _ => {}
        }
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
                self.active_search_query = if q.is_empty() { None } else { Some(q) };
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
                self.search_input.set_mode(ViMode::Insert);
            }
            KeyCode::Char('r') => {
                self.hydrated_comment_ids.clear();
                self.refresh_active_list();
            }
            KeyCode::Char('s') => self.toggle_selected_star(),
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
                    self.open_file(file, None);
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
        let Some(clients) = self.clients.clone() else {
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
            match clients.drive.set_starred(&file.id, new_starred).await {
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
        let Some(clients) = self.clients.clone() else {
            self.toast_warning("Sign in first (`L`) to create files");
            return;
        };
        let tx = self.bg_tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            match clients.drive.create_file(&title, kind).await {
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
        let mut desired_cursor: Option<(u16, u16)> = None;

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

            let page_search_h = if self.page_search_active { 3 } else { 0 };
            let layout = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(1),
                    Constraint::Length(page_search_h),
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
                ActiveView::Doc(doc) => {
                    render_doc_page(
                        layout[0],
                        buf,
                        doc,
                        me.as_ref(),
                        Utc::now(),
                        &mut self.hyperlinks,
                    );
                }
                ActiveView::Sheet(sheet) => {
                    render_sheet_page(layout[0], buf, sheet, Utc::now());
                }
            }

            if self.page_search_active && layout[1].height >= 3 {
                let block = Block::default()
                    .title(" Search (Enter: jump · Esc: close) ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme::accent_style())
                    .style(Style::default().bg(ratatui::style::Color::Reset));
                let inner = block.inner(layout[1]);
                block.render(layout[1], buf);
                desired_cursor = self.page_search_input.render(inner, buf, true);
            }

            // Footer
            DynamicFooter::new(&self.footer).render(layout[2], buf);

            // Modals layered cleanly on top
            if self.create_modal.open {
                desired_cursor = self.create_modal.render(full, buf);
            }
            if self.snooze_modal.open {
                self.snooze_modal.render(full, buf);
            }
            if self.comment_modal.open {
                desired_cursor = self.comment_modal.render(full, buf);
            }
            if self.link_picker.open {
                self.link_picker.render(full, buf);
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
        self.footer.right_text = self.last_sync_label.clone();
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
                    KeyHint::enabled("Enter", "Open"),
                    KeyHint::enabled("1-4/Tab", "Tabs"),
                    KeyHint::enabled("T", "Type"),
                    KeyHint::enabled("/", "Search"),
                    KeyHint::enabled("n/N", "New Doc/Sheet"),
                    KeyHint::enabled("s", "Star"),
                    KeyHint::enabled("z", "Snooze"),
                    KeyHint::enabled("q", "Quit"),
                ];
            }
            ActiveView::Doc(doc) => {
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
                    vec![
                        KeyHint::enabled("Tab", "Layout"),
                        KeyHint::enabled("r", "Reply"),
                        KeyHint::enabled("e", "Edit"),
                        KeyHint::enabled("x", "Resolve"),
                        KeyHint::enabled("f", "Filter"),
                        KeyHint::enabled("S", "Sort"),
                        KeyHint::enabled("c/C", "New"),
                        KeyHint::enabled("q", "Back"),
                    ]
                } else {
                    vec![
                        KeyHint::enabled("Tab", "Comments"),
                        KeyHint::enabled("o", "Outline"),
                        KeyHint::enabled("t", "Fold"),
                        KeyHint::enabled("v/V", "Visual"),
                        KeyHint::enabled("c/C", "Comment"),
                        KeyHint::enabled("/", "Search"),
                        KeyHint::enabled("O", "Links"),
                        KeyHint::enabled("H", "Sugg"),
                        KeyHint::enabled("q", "Back"),
                    ]
                };
            }
            ActiveView::Sheet(sheet) => {
                let tab_name = sheet
                    .workbook
                    .active()
                    .map(|g| g.title.as_str())
                    .unwrap_or("Sheet");
                self.footer.summary = format!(
                    "Sheet · {} · [{tab_name}] · R{}C{}",
                    sheet.file.name,
                    sheet.cursor_row + 1,
                    sheet.cursor_col + 1
                );
                self.footer.hints = if sheet.pane_mode == SheetPaneMode::CommentsSplit {
                    vec![
                        KeyHint::enabled("Tab", "Layout"),
                        KeyHint::enabled("r", "Reply"),
                        KeyHint::enabled("x", "Resolve"),
                        KeyHint::enabled("f", "Filter"),
                        KeyHint::enabled("S", "Sort"),
                        KeyHint::enabled("q", "Back"),
                    ]
                } else {
                    vec![
                        KeyHint::enabled("hjkl", "Move"),
                        KeyHint::enabled("[/]", "Tab"),
                        KeyHint::enabled("v", "Range"),
                        KeyHint::enabled("y", "Yank"),
                        KeyHint::enabled("Tab", "Comments"),
                        KeyHint::enabled("c/C", "Comment"),
                        KeyHint::enabled("W", "Wrap"),
                        KeyHint::enabled("O", "Links"),
                        KeyHint::enabled("q", "Back"),
                    ]
                };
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

fn doc_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Google Docs Navigation",
            vec![
                HelpEntry::new("j / k / h / l", "Vim cursor movement"),
                HelpEntry::new("0 / $ / gg / G", "Line start/end, doc top/bottom"),
                HelpEntry::new("Ctrl+d / Ctrl+u", "Half-page scroll"),
                HelpEntry::new("v / V", "Visual character / line selection"),
                HelpEntry::new("t", "Toggle heading fold"),
                HelpEntry::new("o", "Open Tabs & Document Outline modal"),
                HelpEntry::new("[ / ] / gt / gT", "Switch document tabs"),
                HelpEntry::new("/ / n / N / * / #", "Search & word-under-cursor search"),
                HelpEntry::new("O / y", "Link picker (cross-opens Docs/Sheets) / Yank"),
            ],
        ),
        HelpSection::new(
            "Comments & Review",
            vec![
                HelpEntry::new(
                    "Tab / Shift+Tab",
                    "Cycle Doc (split) → Comments → Doc (full)",
                ),
                HelpEntry::new("c / C", "New quoted comment / doc-level comment"),
                HelpEntry::new("r / e / x", "Reply / Edit / Resolve-Reopen (in Comments)"),
                HelpEntry::new("f / S", "Cycle comment filter / Toggle sort"),
                HelpEntry::new("H", "Toggle inline suggested edits visibility"),
                HelpEntry::new("q / Esc", "Return to Dashboard"),
            ],
        ),
    ]
}

fn sheet_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Google Sheets Navigation",
            vec![
                HelpEntry::new("h / j / k / l", "Move active cell"),
                HelpEntry::new("0 / $ / gg / G", "Row/sheet edges"),
                HelpEntry::new("Ctrl+d / Ctrl+u", "Jump 15 rows down / up"),
                HelpEntry::new("[ / ] / gt / gT", "Switch worksheet tabs"),
                HelpEntry::new("v", "Toggle Visual range selection"),
                HelpEntry::new("W", "Toggle cell wrap / horizontal overflow"),
                HelpEntry::new("/ / n / N", "Search cells & jump matches"),
                HelpEntry::new("O / y", "Link picker (cross-opens Docs/Sheets) / Yank TSV"),
            ],
        ),
        HelpSection::new(
            "Comments & Cell Notes",
            vec![
                HelpEntry::new(
                    "Tab / Shift+Tab",
                    "Cycle Grid (split) → Comments → Grid (full)",
                ),
                HelpEntry::new("c / C", "New cell-quoted comment / sheet comment"),
                HelpEntry::new("r / e / x", "Reply / Edit / Resolve-Reopen (in Comments)"),
                HelpEntry::new("f / S", "Cycle filter / Toggle sort"),
                HelpEntry::new("q / Esc", "Return to Dashboard"),
            ],
        ),
    ]
}
