//! Google Sheets Viewer & WYSIWYG Vim Editor (`SheetPage`).
//!
//! Features:
//! - 2-line frameless header with OSC 8 clickable title, `[M] Viewing`/`[M] Editing` pill,
//!   `[Read-Only]`, `[= Formulas]`, unsaved/saving badge, comment filter summary, and
//!   auto-windowed powerline worksheet tab pills tinted by `tabColorStyle`/`tabColor`.
//! - Persistent red error banner (`SAVE FAILED [Ctrl+S: Retry · Ctrl+Q: Discard]`) on flush error.
//! - Frameless grid with calibrated Mocha/Latte palette, frozen rows & frozen columns separated by
//!   heavy blue rules (`━`/`┿`/`┃`/`╂`), `‹`/`›` off-screen populated-column indicators, real
//!   multi-line wrapped rows (`MAX_WRAP_LINES_PER_ROW = 4` + `|` dividers), zero-height
//!   `Modifier::UNDERLINED` cell borders, collision-safe `Wrap:OFF` overflow, Checkboxes, Dropdown
//!   pills, Smart Chips, brightened foreground colors, red `#ERROR`, in-cell comment/note badges,
//!   vertical merge text preservation, live `/` search cell highlighting + `[i/N]` bar, and
//!   contextual formula bar with Visual range `Count · Sum · Avg · Min · Max` stats.
//! - Full Wave 2 Comments sidebar parity (`render_doc_comments_sidebar`, `CommentFilterConfig`,
//!   `CommentsSidebarState`, `J`/`K`, `Enter`, `t`/`T`, `n`/`p`, `e`/`E`, Drive v3 CRUD).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::{DateTime, Utc};
use dash_ui::modals::LinkItem;
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::model::doc::RgbColor;
use crate::model::sheet::{
    adapt_sheet_bg, brighten_for_dark_bg, brighten_tab_color, CellData, CellFormat, ColorStyle,
    GoogleSpreadsheet, GridRange, SheetCellChip, SheetTextFormat, TextLink,
};
use crate::model::{CommentBaseFilter, CommentFilterConfig, DriveComment, DriveFile, DriveUser};
use crate::sheets::a1::{
    col_index_to_letters, encode_tsv_rfc4180, format_cell_a1, parse_tsv_rfc4180,
};
use crate::sheets::batch::SheetPendingBatch;
use crate::sheets::editor::{
    apply_local_cell_edit, FloatingCellEditor, SheetClipboard, SheetUndoEntry,
};
use crate::sheets::grid::{WorkbookState, WorksheetGrid};
use crate::ui::comments::{
    filter_and_sort_doc_comments, render_doc_comments_sidebar, AiSidebarContext,
    CommentComposerModal, CommentFilterCounts, CommentsSidebarState, DisplayComment,
};
use crate::ui::dashboard::{truncate_str, PILL_LEFT, PILL_RIGHT};

/// Maximum wrapped terminal lines rendered per row when `wrap_cells` is enabled (`W`).
pub const MAX_WRAP_LINES_PER_ROW: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetPaneMode {
    GridFull,
    GridSplit,
    CommentsSplit,
}

impl SheetPaneMode {
    pub fn next(self) -> Self {
        match self {
            Self::GridSplit => Self::CommentsSplit,
            Self::CommentsSplit => Self::GridFull,
            Self::GridFull => Self::GridSplit,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::GridSplit => Self::GridFull,
            Self::CommentsSplit => Self::GridSplit,
            Self::GridFull => Self::CommentsSplit,
        }
    }
}

/// Complete live state for an opened Google Sheet (`SheetPage`).
#[derive(Debug, Clone)]
pub struct SheetPageState {
    pub file: DriveFile,
    pub workbook: WorkbookState,
    pub pane_mode: SheetPaneMode,
    pub user_overrode_pane: bool,

    // Viewing vs Editing mode (`M`), formula display (`=`), wrapping (`W`), row dividers (`|`)
    pub editing: bool,
    pub show_formulas: bool,
    pub wrap_cells: bool,
    pub show_row_dividers: bool,
    pub count_prefix: Option<usize>,
    pub comments_width_pct: u16,

    // Grid cursor & viewport
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll_row: usize,
    pub scroll_col: usize,
    pub view_rows: usize,
    pub visual_anchor: Option<(usize, usize)>,
    /// Screen rect of the active cell computed during `render_grid` (for cell-anchored editor!).
    pub active_cell_screen_rect: Option<Rect>,
    pub grid_screen_rect: Rect,
    /// Last rendered column widths (cached so `[` / `]` width overrides start from real auto-fit width).
    pub last_col_widths: Vec<usize>,

    // Search
    pub search_query: Option<String>,
    pub search_matches: Vec<(usize, usize)>,
    pub search_match_idx: usize,

    // Comments & Notes (Wave 2 parity!)
    pub comments: Vec<DriveComment>,
    pub comment_cfg: CommentFilterConfig,
    pub comment_cursor: usize,
    pub comment_anchors: HashMap<String, (usize, usize)>,
    pub all_tab_anchors: HashMap<String, usize>,
    pub displayed_comments: Vec<DisplayComment>,
    pub comments_sidebar: CommentsSidebarState,
    pub chunk_in_flight: bool,

    // Editing, clipboard, unified undo/redo, and safe non-losing batching
    pub cell_editor: FloatingCellEditor,
    pub clipboard: SheetClipboard,
    pub pending_batch: SheetPendingBatch,
    /// Parked failed batch `(batch, error)` — NEVER drained & lost on HTTP error!
    pub failed_batch: Option<(SheetPendingBatch, String)>,
    pub undo_stack: Vec<SheetUndoEntry>,
    pub redo_stack: Vec<SheetUndoEntry>,
    pub last_edit_at: Option<Instant>,
    pub saving: bool,
}

impl SheetPageState {
    pub fn new(
        file: DriveFile,
        workbook: WorkbookState,
        comments: Vec<DriveComment>,
        wrap_cells: bool,
        initial_row: usize,
        initial_col: usize,
    ) -> Self {
        let has_open = comments.iter().any(|c| !c.deleted && !c.resolved);
        let pane_mode = if has_open {
            SheetPaneMode::GridSplit
        } else {
            SheetPaneMode::GridFull
        };
        let mut st = Self {
            file,
            workbook,
            pane_mode,
            user_overrode_pane: false,
            editing: false,
            show_formulas: false,
            wrap_cells,
            show_row_dividers: false,
            count_prefix: None,
            comments_width_pct: 30,
            cursor_row: initial_row,
            cursor_col: initial_col,
            scroll_row: initial_row.saturating_sub(2),
            scroll_col: 0,
            view_rows: 24,
            visual_anchor: None,
            active_cell_screen_rect: None,
            grid_screen_rect: Rect::default(),
            last_col_widths: Vec::new(),
            search_query: None,
            search_matches: Vec::new(),
            search_match_idx: 0,
            comments,
            comment_cfg: CommentFilterConfig::default(),
            comment_cursor: 0,
            comment_anchors: HashMap::new(),
            all_tab_anchors: HashMap::new(),
            displayed_comments: Vec::new(),
            comments_sidebar: CommentsSidebarState::default(),
            chunk_in_flight: false,
            cell_editor: FloatingCellEditor::default(),
            clipboard: SheetClipboard::default(),
            pending_batch: SheetPendingBatch::default(),
            failed_batch: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_edit_at: None,
            saving: false,
        };
        st.recompute_all_tab_anchors();
        st.recompute_comment_views(None);
        st
    }

    pub fn can_edit(&self) -> bool {
        self.file.capabilities.can_edit
    }

    pub fn unsaved_count(&self) -> usize {
        self.pending_batch.op_count()
            + self
                .failed_batch
                .as_ref()
                .map(|(b, _)| b.op_count())
                .unwrap_or(0)
    }

    /// Update workbook/grid in place on `BgEvent::SheetLoaded` (after formula/structural reload
    /// or `R` refresh), preserving editing mode, cursor, active tab, undo/redo, clipboard, search,
    /// column width overrides, toggles, and any new `pending_batch` edits typed while in flight.
    pub fn update_workbook_in_place(
        &mut self,
        file: DriveFile,
        ss: GoogleSpreadsheet,
        gid: Option<i64>,
        me: Option<&DriveUser>,
    ) {
        // Keep the user's live active tab over a stale request `gid` if they switched tabs in flight!
        let cur_gid = self.workbook.active().map(|g| g.sheet_id).or(gid);
        let old_overrides: HashMap<i64, HashMap<usize, usize>> = self
            .workbook
            .sheets
            .iter()
            .filter(|g| !g.col_width_overrides.is_empty())
            .map(|g| (g.sheet_id, g.col_width_overrides.clone()))
            .collect();

        let mut new_wb = WorkbookState::from_spreadsheet(&ss, cur_gid);
        for grid in &mut new_wb.sheets {
            if let Some(ov) = old_overrides.get(&grid.sheet_id) {
                grid.col_width_overrides = ov.clone();
            }
            // Re-apply unsaved edits WITHOUT inflating `grid.loaded_rows` past the fetched chunk!
            reapply_pending_cell_values_preserving_loaded_rows(
                grid,
                &self.pending_batch,
                self.failed_batch.as_ref().map(|(b, _)| b),
            );
        }

        self.file = file;
        self.workbook = new_wb;
        self.chunk_in_flight = false;
        if let Some(grid) = self.workbook.active() {
            self.cursor_row = self.cursor_row.min(grid.total_rows.saturating_sub(1));
            self.cursor_col = self.cursor_col.min(grid.total_cols.saturating_sub(1));
        }
        // Recompute active search matches in place without teleporting cursor back to match 0!
        if let Some(q) = self.search_query.clone() {
            self.search_matches = self
                .workbook
                .active()
                .map(|g| g.search_cells(&q))
                .unwrap_or_default();
            if self.search_matches.is_empty() {
                self.search_match_idx = 0;
            } else {
                self.search_match_idx = self.search_match_idx.min(self.search_matches.len() - 1);
            }
        }
        self.recompute_all_tab_anchors();
        self.recompute_comment_views(me);
    }

    /// Re-apply any unsaved `pending_batch` / `failed_batch` cell values onto a grid whose chunk
    /// just arrived, without altering `grid.loaded_rows`.
    pub fn reapply_unsaved_edits_to_sheet(&mut self, sheet_id: i64) {
        if let Some(grid) = self
            .workbook
            .sheets
            .iter_mut()
            .find(|g| g.sheet_id == sheet_id)
        {
            reapply_pending_cell_values_preserving_loaded_rows(
                grid,
                &self.pending_batch,
                self.failed_batch.as_ref().map(|(b, _)| b),
            );
        }
    }

    pub fn set_comments(&mut self, comments: Vec<DriveComment>, me: Option<&DriveUser>) {
        let has_open = comments.iter().any(|c| !c.deleted && !c.resolved);
        self.comments = comments;
        if !self.user_overrode_pane {
            self.pane_mode = if has_open {
                SheetPaneMode::GridSplit
            } else {
                SheetPaneMode::GridFull
            };
        }
        self.recompute_all_tab_anchors();
        self.recompute_comment_views(me);
    }

    pub fn recompute_all_tab_anchors(&mut self) {
        self.all_tab_anchors.clear();
        for comment in &self.comments {
            if comment.deleted {
                continue;
            }
            let Some(quoted) = comment.quoted_text() else {
                continue;
            };
            let needle = quoted.trim().to_ascii_lowercase();
            if needle.len() < 2 {
                continue;
            }
            'tabs: for (ti, grid) in self.workbook.sheets.iter().enumerate() {
                for row in &grid.rows {
                    for cell in row {
                        let disp = cell.display_value();
                        if !disp.is_empty() && disp.to_ascii_lowercase().contains(&needle) {
                            self.all_tab_anchors.insert(comment.id.clone(), ti);
                            break 'tabs;
                        }
                    }
                }
            }
        }
    }

    pub fn open_comment_counts(&self) -> (usize, usize) {
        let total = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved)
            .count();
        let tab = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved)
            .filter(|c| {
                self.all_tab_anchors
                    .get(&c.id)
                    .map(|&ti| ti == self.workbook.active_sheet)
                    .unwrap_or(true)
            })
            .count();
        (tab, total)
    }

    pub fn compute_filter_counts(&self, me: Option<&DriveUser>) -> CommentFilterCounts {
        let mut counts = CommentFilterCounts::default();
        let multi = self.workbook.sheets.len() > 1;
        for c in &self.comments {
            if c.deleted {
                continue;
            }
            let on_tab = !multi
                || self
                    .all_tab_anchors
                    .get(&c.id)
                    .map(|&ti| ti == self.workbook.active_sheet)
                    .unwrap_or(true);
            counts.all_tabs += 1;
            if !self.comment_cfg.all_tabs && !on_tab {
                continue;
            }
            counts.open_and_resolved += 1;
            if !c.resolved {
                counts.open_only += 1;
            }
            if c.is_for_user(me) {
                counts.for_you += 1;
            }
        }
        counts
    }

    pub fn apply_comment_filter_config(
        &mut self,
        cfg: CommentFilterConfig,
        me: Option<&DriveUser>,
    ) {
        self.comment_cfg = cfg;
        if cfg.base == CommentBaseFilter::Hidden {
            self.pane_mode = SheetPaneMode::GridFull;
            self.user_overrode_pane = true;
        } else if self.pane_mode == SheetPaneMode::GridFull {
            self.pane_mode = SheetPaneMode::GridSplit;
            self.user_overrode_pane = true;
        }
        self.recompute_comment_views(me);
    }

    pub fn recompute_comment_views(&mut self, me: Option<&DriveUser>) {
        let prev_id = self.selected_comment().map(|c| c.id.clone());
        self.comment_anchors.clear();
        let mut order_map = HashMap::new();

        if let Some(grid) = self.workbook.active() {
            for comment in &self.comments {
                if let Some(quoted) = comment.quoted_text() {
                    let needle = quoted.trim().to_ascii_lowercase();
                    if needle.len() < 2 {
                        continue;
                    }
                    'search: for (r_idx, row) in grid.rows.iter().enumerate() {
                        for (c_idx, cell) in row.iter().enumerate() {
                            let disp = cell.display_value();
                            if !disp.is_empty() && disp.to_ascii_lowercase().contains(&needle) {
                                self.comment_anchors
                                    .insert(comment.id.clone(), (r_idx, c_idx));
                                order_map.insert(comment.id.clone(), r_idx * 10_000 + c_idx);
                                break 'search;
                            }
                        }
                    }
                }
            }
        }

        let multi = self.workbook.sheets.len() > 1;
        let mut items = filter_and_sort_doc_comments(
            &self.comments,
            &order_map,
            &self.all_tab_anchors,
            self.workbook.active_sheet,
            multi,
            self.comment_cfg,
            me,
        );
        // Replace `L{n}` anchor labels with crisp A1 cell labels (e.g. `C5`)!
        for dc in &mut items {
            if let Some(&(r, c)) = self.comment_anchors.get(&dc.comment.id) {
                dc.anchor_label = Some(format_cell_a1(r, c));
            }
        }
        self.displayed_comments = items;

        if let Some(pid) = prev_id {
            if let Some(pos) = self
                .displayed_comments
                .iter()
                .position(|d| d.comment.id == pid)
            {
                self.comment_cursor = pos;
                return;
            }
        }
        if !self.displayed_comments.is_empty() {
            self.comment_cursor = self.comment_cursor.min(self.displayed_comments.len() - 1);
        } else {
            self.comment_cursor = 0;
        }
    }

    /// Step to next/prev visible comment thread from either Grid or Comments focus (`J`/`K`),
    /// auto-revealing Comments split if hidden and jumping to the anchored cell!
    pub fn step_comment_thread(&mut self, forward: bool, me: Option<&DriveUser>) {
        if self.pane_mode == SheetPaneMode::GridFull {
            if self.comment_cfg.base == CommentBaseFilter::Hidden {
                self.comment_cfg.base = CommentBaseFilter::OpenOnly;
                self.recompute_comment_views(me);
            }
            if self.displayed_comments.is_empty()
                && self.comment_cfg.base == CommentBaseFilter::OpenOnly
                && self.comments.iter().any(|c| !c.deleted && c.resolved)
            {
                self.comment_cfg.base = CommentBaseFilter::OpenAndResolved;
                self.recompute_comment_views(me);
            }
            self.pane_mode = SheetPaneMode::GridSplit;
            self.user_overrode_pane = true;
        }
        if self.displayed_comments.is_empty() {
            return;
        }
        if forward {
            self.comment_cursor = (self.comment_cursor + 1) % self.displayed_comments.len();
        } else {
            self.comment_cursor = (self.comment_cursor + self.displayed_comments.len() - 1)
                % self.displayed_comments.len();
        }
        self.comments_sidebar.selected_msg_idx = 0;
        self.comments_sidebar.msg_explicitly_focused = false;
        if let Some(dc) = self.displayed_comments.get(self.comment_cursor).cloned() {
            self.comments_sidebar.expand_thread(&dc);
        }
        self.comments_sidebar.pending_scroll_to_selected = true;
        self.sync_cursor_to_comment(me);
    }

    pub fn sync_cursor_to_comment(&mut self, me: Option<&DriveUser>) {
        let Some(dc) = self.displayed_comments.get(self.comment_cursor).cloned() else {
            return;
        };
        if let Some(ti) = dc.anchor_tab_idx {
            if ti != self.workbook.active_sheet && ti < self.workbook.sheets.len() {
                self.switch_sheet(ti, me);
                if let Some(pos) = self
                    .displayed_comments
                    .iter()
                    .position(|d| d.comment.id == dc.comment.id)
                {
                    self.comment_cursor = pos;
                }
            }
        }
        if let Some(&(r, c)) = self.comment_anchors.get(&dc.comment.id) {
            self.cursor_row = r;
            self.cursor_col = c;
        }
    }

    pub fn selection_bounds(&self) -> (usize, usize, usize, usize) {
        if let Some((ar, ac)) = self.visual_anchor {
            (
                ar.min(self.cursor_row),
                ac.min(self.cursor_col),
                ar.max(self.cursor_row),
                ac.max(self.cursor_col),
            )
        } else {
            (
                self.cursor_row,
                self.cursor_col,
                self.cursor_row,
                self.cursor_col,
            )
        }
    }

    /// Merge-aware cursor step that skips hidden rows/cols!
    pub fn move_cursor(&mut self, dr: isize, dc: isize) {
        let Some(grid) = self.workbook.active() else {
            return;
        };
        let (nr, nc) = grid.move_cell(self.cursor_row, self.cursor_col, dr, dc);
        self.cursor_row = nr;
        self.cursor_col = nc;
    }

    pub fn block_jump(&mut self, dr: isize, dc: isize) {
        let Some(grid) = self.workbook.active() else {
            return;
        };
        let (nr, nc) = grid.block_jump(self.cursor_row, self.cursor_col, dr, dc);
        self.cursor_row = nr;
        self.cursor_col = nc;
    }

    pub fn switch_sheet(&mut self, idx: usize, me: Option<&DriveUser>) {
        if idx < self.workbook.sheets.len() {
            self.workbook.active_sheet = idx;
            self.cursor_row = 0;
            self.cursor_col = 0;
            self.scroll_row = 0;
            self.scroll_col = 0;
            self.visual_anchor = None;
            self.search_matches.clear();
            if let Some(q) = self.search_query.clone() {
                self.search_matches = self
                    .workbook
                    .active()
                    .map(|g| g.search_cells(&q))
                    .unwrap_or_default();
                self.search_match_idx = 0;
            }
            self.recompute_comment_views(me);
        }
    }

    pub fn run_search(&mut self, query: &str) -> usize {
        let q = query.trim().to_string();
        if q.is_empty() {
            self.search_query = None;
            self.search_matches.clear();
            return 0;
        }
        self.search_query = Some(q.clone());
        self.search_matches = self
            .workbook
            .active()
            .map(|g| g.search_cells(&q))
            .unwrap_or_default();
        if !self.search_matches.is_empty() {
            self.search_match_idx = 0;
            let (r, c) = self.search_matches[0];
            self.cursor_row = r;
            self.cursor_col = c;
        }
        self.search_matches.len()
    }

    pub fn next_search_match(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        if forward {
            self.search_match_idx = (self.search_match_idx + 1) % self.search_matches.len();
        } else {
            self.search_match_idx =
                (self.search_match_idx + self.search_matches.len() - 1) % self.search_matches.len();
        }
        let (r, c) = self.search_matches[self.search_match_idx];
        self.cursor_row = r;
        self.cursor_col = c;
    }

    pub fn selected_comment(&self) -> Option<&DriveComment> {
        self.displayed_comments
            .get(self.comment_cursor)
            .map(|d| &d.comment)
    }

    /// Collect all URLs in priority order: active cell -> active row -> rest of active tab -> comments!
    pub fn all_links_prioritized(&self) -> Vec<LinkItem> {
        let mut priority = Vec::new();
        let mut row_links = Vec::new();
        let mut rest = Vec::new();

        if let Some(grid) = self.workbook.active() {
            for (r_idx, row) in grid.rows.iter().enumerate() {
                for (c_idx, cell) in row.iter().enumerate() {
                    let a1 = format_cell_a1(r_idx, c_idx);
                    let disp = cell.display_value();
                    let cell_urls = cell.all_urls();
                    let mut items = Vec::new();
                    for url in cell_urls {
                        let lbl = if disp.is_empty() {
                            format!("{a1} — {url}")
                        } else {
                            format!("{a1} — {disp}")
                        };
                        items.push(LinkItem::new(lbl, url));
                    }
                    // Also pick up plain URLs embedded in text
                    if !disp.is_empty() {
                        for plain in dash_ui::modals::LinkPickerModal::extract_links(&disp, &[]) {
                            items.push(LinkItem::new(format!("{a1} — {}", plain.label), plain.url));
                        }
                    }
                    if r_idx == self.cursor_row && c_idx == self.cursor_col {
                        priority.extend(items);
                    } else if r_idx == self.cursor_row {
                        row_links.extend(items);
                    } else {
                        rest.extend(items);
                    }
                }
            }
        }

        // Comment URLs
        for c in &self.comments {
            if c.deleted {
                continue;
            }
            let mut txt = c.content.clone();
            for r in &c.replies {
                if !r.deleted {
                    txt.push('\n');
                    txt.push_str(&r.content);
                }
            }
            rest.extend(dash_ui::modals::LinkPickerModal::extract_links(&txt, &[]));
        }

        priority.extend(row_links);
        priority.extend(rest);
        dash_ui::modals::LinkPickerModal::extract_links("", &priority)
    }

    pub fn active_cell_deep_link(&self) -> String {
        let base = self.file.web_url();
        let gid = self.workbook.active().map(|g| g.sheet_id).unwrap_or(0);
        let (r1, c1, r2, c2) = self.selection_bounds();
        let range = if r1 == r2 && c1 == c2 {
            format_cell_a1(r1, c1)
        } else {
            format!("{}:{}", format_cell_a1(r1, c1), format_cell_a1(r2, c2))
        };
        format!("{base}#gid={gid}&range={range}")
    }

    /// Yank active cell or Visual range into structured clipboard (raw formulas) and return
    /// RFC4180-quoted TSV for OS clipboard!
    pub fn yank_selection(&mut self) -> String {
        let Some(grid) = self.workbook.active() else {
            return String::new();
        };
        let (r1, c1, r2, c2) = self.selection_bounds();
        let mut cells = Vec::new();
        let mut disp_rows = Vec::new();
        for r in r1..=r2 {
            let mut raw_row = Vec::new();
            let mut disp_row = Vec::new();
            for c in c1..=c2 {
                raw_row.push(grid.editable_value(r, c));
                disp_row.push(grid.display_value(r, c));
            }
            cells.push(raw_row);
            disp_rows.push(disp_row);
        }
        self.clipboard = SheetClipboard {
            origin_row: r1,
            origin_col: c1,
            cells,
        };
        self.visual_anchor = None;
        encode_tsv_rfc4180(&disp_rows)
    }

    /// Parse pasted RFC4180 TSV matrix (e.g. from bracketed paste) into cell edits at cursor.
    pub fn paste_tsv_at_cursor(&mut self, tsv: &str) -> usize {
        let matrix = parse_tsv_rfc4180(tsv);
        let mut edits = Vec::new();
        for (ro, row) in matrix.into_iter().enumerate() {
            for (co, val) in row.into_iter().enumerate() {
                edits.push((self.cursor_row + ro, self.cursor_col + co, val));
            }
        }
        let n = edits.len();
        self.apply_cell_edits(edits);
        n
    }

    /// Apply one or more `(row, col, new_raw_value)` cell edits with unified undo tracking & batch queueing.
    pub fn apply_cell_edits(&mut self, edits: Vec<(usize, usize, String)>) {
        if edits.is_empty() {
            return;
        }
        let sheet_idx = self.workbook.active_sheet;
        let Some(grid) = self.workbook.active_mut() else {
            return;
        };
        let sheet_title = grid.title.clone();
        let mut undo_changes = Vec::new();
        for (r, c, new_raw) in edits {
            let (ar, ac) = grid.anchor_of(r, c);
            let old_raw = grid.editable_value(ar, ac);
            if old_raw == new_raw {
                continue;
            }
            let cell = grid.cell_mut(ar, ac);
            apply_local_cell_edit(cell, &new_raw);
            self.pending_batch
                .queue_cell_value(sheet_title.clone(), ar, ac, new_raw.clone());
            undo_changes.push((ar, ac, old_raw, new_raw));
        }
        if !undo_changes.is_empty() {
            self.undo_stack.push(SheetUndoEntry::CellValues {
                sheet_idx,
                changes: undo_changes,
            });
            self.redo_stack.clear();
            self.last_edit_at = Some(Instant::now());
        }
    }

    /// Apply a cell note update with unified undo/redo tracking!
    pub fn apply_cell_note(&mut self, row: usize, col: usize, new_note: String) {
        let sheet_idx = self.workbook.active_sheet;
        let Some(grid) = self.workbook.active_mut() else {
            return;
        };
        let (ar, ac) = grid.anchor_of(row, col);
        let sid = grid.sheet_id;
        let cell = grid.cell_mut(ar, ac);
        let old_note = cell.note.clone();
        let normalized = if new_note.trim().is_empty() {
            None
        } else {
            Some(new_note.clone())
        };
        if old_note == normalized {
            return;
        }
        cell.note = normalized.clone();
        self.pending_batch
            .queue_cell_note(sid, ar, ac, normalized.as_deref().unwrap_or(""));
        self.undo_stack.push(SheetUndoEntry::CellNote {
            sheet_idx,
            row: ar,
            col: ac,
            old_note,
            new_note: normalized,
        });
        self.redo_stack.clear();
        self.last_edit_at = Some(Instant::now());
    }

    /// Apply a cell hyperlink update (`Ctrl+K`) preserving other formatting + unified undo tracking!
    pub fn apply_cell_hyperlink(&mut self, row: usize, col: usize, text: &str, url: &str) {
        let sheet_idx = self.workbook.active_sheet;
        let Some(grid) = self.workbook.active_mut() else {
            return;
        };
        let (ar, ac) = grid.anchor_of(row, col);
        let sid = grid.sheet_id;
        let old_raw = grid.editable_value(ar, ac);
        let old_url = grid
            .cell(ar, ac)
            .and_then(|c| c.hyperlink.clone().or_else(|| c.primary_url()));
        let url_opt = crate::docs::editor::normalize_link_url(url);
        let cell = grid.cell_mut(ar, ac);
        let final_text = if text.is_empty() {
            cell.display_value()
        } else {
            text.to_string()
        };
        if old_raw == final_text && old_url == url_opt {
            return;
        }
        apply_local_cell_edit(cell, &final_text);
        cell.hyperlink = url_opt.clone();
        let fmt = cell
            .effective_format
            .get_or_insert_with(CellFormat::default);
        let tf = fmt.text_format.get_or_insert_with(SheetTextFormat::default);
        tf.link = url_opt.as_ref().map(|u| TextLink { uri: u.clone() });
        self.pending_batch
            .queue_cell_hyperlink(sid, ar, ac, &final_text, url_opt.as_deref());
        self.undo_stack.push(SheetUndoEntry::CellHyperlink {
            sheet_idx,
            row: ar,
            col: ac,
            old_raw,
            old_url,
            new_raw: final_text,
            new_url: url_opt,
        });
        self.redo_stack.clear();
        self.last_edit_at = Some(Instant::now());
    }

    /// Apply a formatting mutation over the active selection with granular `repeatCell` masks + undo!
    pub fn apply_selection_format(&mut self, action: crate::ui::modals::SheetFormatAction) {
        use crate::ui::modals::SheetFormatAction;
        let (r1, c1, r2, c2) = self.selection_bounds();
        let sheet_idx = self.workbook.active_sheet;
        let Some(grid) = self.workbook.active_mut() else {
            return;
        };
        let sid = grid.sheet_id;

        // Read toggle reference from anchor cell
        let (ar, ac) = grid.anchor_of(r1, c1);
        let ref_bold = grid.cell(ar, ac).is_some_and(CellData::is_bold);
        let ref_italic = grid.cell(ar, ac).is_some_and(CellData::is_italic);
        let ref_strike = grid.cell(ar, ac).is_some_and(CellData::is_strikethrough);
        let ref_wrap = grid
            .cell(ar, ac)
            .and_then(|c| c.effective_format.as_ref())
            .and_then(|f| f.wrap_strategy.as_deref())
            .is_some_and(|w| w.eq_ignore_ascii_case("WRAP"));

        let mut undo_changes = Vec::new();
        for r in r1..=r2 {
            for c in c1..=c2 {
                let cell = grid.cell_mut(r, c);
                let old_fmt = cell.effective_format.clone();
                let fmt = cell
                    .effective_format
                    .get_or_insert_with(CellFormat::default);
                match &action {
                    SheetFormatAction::ToggleBold => {
                        let tf = fmt.text_format.get_or_insert_with(SheetTextFormat::default);
                        tf.bold = Some(!ref_bold);
                    }
                    SheetFormatAction::ToggleItalic => {
                        let tf = fmt.text_format.get_or_insert_with(SheetTextFormat::default);
                        tf.italic = Some(!ref_italic);
                    }
                    SheetFormatAction::ToggleStrike => {
                        let tf = fmt.text_format.get_or_insert_with(SheetTextFormat::default);
                        tf.strikethrough = Some(!ref_strike);
                    }
                    SheetFormatAction::Align(a) => {
                        fmt.horizontal_alignment = Some((*a).to_string());
                    }
                    SheetFormatAction::ToggleWrap => {
                        fmt.wrap_strategy =
                            Some(if ref_wrap { "OVERFLOW_CELL" } else { "WRAP" }.into());
                    }
                    SheetFormatAction::SetFill(rgb_opt) => {
                        fmt.background_color = *rgb_opt;
                        fmt.background_color_style = rgb_opt.map(|rgb| ColorStyle {
                            rgb_color: Some(rgb),
                        });
                    }
                    SheetFormatAction::None | SheetFormatAction::Close => return,
                }
                undo_changes.push((r, c, old_fmt, cell.effective_format.clone()));
            }
        }

        // Queue granular repeatCell request (NEVER clobbering untouched styles or links!)
        match action {
            SheetFormatAction::ToggleBold => {
                self.pending_batch.queue_repeat_cell_format(
                    sid,
                    r1,
                    c1,
                    r2,
                    c2,
                    serde_json::json!({ "textFormat": { "bold": !ref_bold } }),
                    "userEnteredFormat.textFormat.bold",
                );
            }
            SheetFormatAction::ToggleItalic => {
                self.pending_batch.queue_repeat_cell_format(
                    sid,
                    r1,
                    c1,
                    r2,
                    c2,
                    serde_json::json!({ "textFormat": { "italic": !ref_italic } }),
                    "userEnteredFormat.textFormat.italic",
                );
            }
            SheetFormatAction::ToggleStrike => {
                self.pending_batch.queue_repeat_cell_format(
                    sid,
                    r1,
                    c1,
                    r2,
                    c2,
                    serde_json::json!({ "textFormat": { "strikethrough": !ref_strike } }),
                    "userEnteredFormat.textFormat.strikethrough",
                );
            }
            SheetFormatAction::Align(a) => {
                self.pending_batch.queue_repeat_cell_format(
                    sid,
                    r1,
                    c1,
                    r2,
                    c2,
                    serde_json::json!({ "horizontalAlignment": a }),
                    "userEnteredFormat.horizontalAlignment",
                );
            }
            SheetFormatAction::ToggleWrap => {
                let strat = if ref_wrap { "OVERFLOW_CELL" } else { "WRAP" };
                self.pending_batch.queue_repeat_cell_format(
                    sid,
                    r1,
                    c1,
                    r2,
                    c2,
                    serde_json::json!({ "wrapStrategy": strat }),
                    "userEnteredFormat.wrapStrategy",
                );
            }
            SheetFormatAction::SetFill(rgb_opt) => {
                self.pending_batch
                    .queue_cell_bg_color(sid, r1, c1, r2, c2, rgb_opt);
            }
            SheetFormatAction::None | SheetFormatAction::Close => return,
        }

        if !undo_changes.is_empty() {
            self.undo_stack.push(SheetUndoEntry::CellFormats {
                sheet_idx,
                changes: undo_changes,
            });
            self.redo_stack.clear();
            self.last_edit_at = Some(Instant::now());
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        match &entry {
            SheetUndoEntry::CellValues { sheet_idx, changes } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let title = grid.title.clone();
                    for (r, c, old_raw, _) in changes {
                        apply_local_cell_edit(grid.cell_mut(*r, *c), old_raw);
                        self.pending_batch
                            .queue_cell_value(title.clone(), *r, *c, old_raw.clone());
                    }
                }
            }
            SheetUndoEntry::CellNote {
                sheet_idx,
                row,
                col,
                old_note,
                ..
            } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let sid = grid.sheet_id;
                    grid.cell_mut(*row, *col).note = old_note.clone();
                    self.pending_batch.queue_cell_note(
                        sid,
                        *row,
                        *col,
                        old_note.as_deref().unwrap_or(""),
                    );
                }
            }
            SheetUndoEntry::CellFormats { sheet_idx, changes } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let sid = grid.sheet_id;
                    for (r, c, old_fmt, _) in changes {
                        grid.cell_mut(*r, *c).effective_format = old_fmt.clone();
                        queue_restore_format(
                            &mut self.pending_batch,
                            sid,
                            *r,
                            *c,
                            old_fmt.as_ref(),
                        );
                    }
                }
            }
            SheetUndoEntry::CellHyperlink {
                sheet_idx,
                row,
                col,
                old_raw,
                old_url,
                ..
            } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let sid = grid.sheet_id;
                    let cell = grid.cell_mut(*row, *col);
                    apply_local_cell_edit(cell, old_raw);
                    cell.hyperlink = old_url.clone();
                    let fmt = cell
                        .effective_format
                        .get_or_insert_with(CellFormat::default);
                    let tf = fmt.text_format.get_or_insert_with(SheetTextFormat::default);
                    tf.link = old_url.as_ref().map(|u| TextLink { uri: u.clone() });
                    self.pending_batch.queue_cell_hyperlink(
                        sid,
                        *row,
                        *col,
                        old_raw,
                        old_url.as_deref(),
                    );
                }
            }
        }
        self.redo_stack.push(entry);
        self.last_edit_at = Some(Instant::now());
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo_stack.pop() else {
            return false;
        };
        match &entry {
            SheetUndoEntry::CellValues { sheet_idx, changes } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let title = grid.title.clone();
                    for (r, c, _, new_raw) in changes {
                        apply_local_cell_edit(grid.cell_mut(*r, *c), new_raw);
                        self.pending_batch
                            .queue_cell_value(title.clone(), *r, *c, new_raw.clone());
                    }
                }
            }
            SheetUndoEntry::CellNote {
                sheet_idx,
                row,
                col,
                new_note,
                ..
            } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let sid = grid.sheet_id;
                    grid.cell_mut(*row, *col).note = new_note.clone();
                    self.pending_batch.queue_cell_note(
                        sid,
                        *row,
                        *col,
                        new_note.as_deref().unwrap_or(""),
                    );
                }
            }
            SheetUndoEntry::CellFormats { sheet_idx, changes } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let sid = grid.sheet_id;
                    for (r, c, _, new_fmt) in changes {
                        grid.cell_mut(*r, *c).effective_format = new_fmt.clone();
                        queue_restore_format(
                            &mut self.pending_batch,
                            sid,
                            *r,
                            *c,
                            new_fmt.as_ref(),
                        );
                    }
                }
            }
            SheetUndoEntry::CellHyperlink {
                sheet_idx,
                row,
                col,
                new_raw,
                new_url,
                ..
            } => {
                if let Some(grid) = self.workbook.sheets.get_mut(*sheet_idx) {
                    let sid = grid.sheet_id;
                    let cell = grid.cell_mut(*row, *col);
                    apply_local_cell_edit(cell, new_raw);
                    cell.hyperlink = new_url.clone();
                    let fmt = cell
                        .effective_format
                        .get_or_insert_with(CellFormat::default);
                    let tf = fmt.text_format.get_or_insert_with(SheetTextFormat::default);
                    tf.link = new_url.as_ref().map(|u| TextLink { uri: u.clone() });
                    self.pending_batch.queue_cell_hyperlink(
                        sid,
                        *row,
                        *col,
                        new_raw,
                        new_url.as_deref(),
                    );
                }
            }
        }
        self.undo_stack.push(entry);
        self.last_edit_at = Some(Instant::now());
        true
    }

    pub fn merge_selection(&mut self) -> bool {
        let (r1, c1, r2, c2) = self.selection_bounds();
        if r1 == r2 && c1 == c2 {
            return false;
        }
        let Some(grid) = self.workbook.active_mut() else {
            return false;
        };
        let sheet_id = grid.sheet_id;
        grid.merges.push(GridRange {
            sheet_id,
            start_row_index: r1,
            end_row_index: r2 + 1,
            start_column_index: c1,
            end_column_index: c2 + 1,
        });
        self.pending_batch.queue_merge(sheet_id, r1, c1, r2, c2);
        self.visual_anchor = None;
        self.last_edit_at = Some(Instant::now());
        true
    }

    pub fn unmerge_selection(&mut self) -> bool {
        let (r1, c1, r2, c2) = self.selection_bounds();
        let Some(grid) = self.workbook.active_mut() else {
            return false;
        };
        let sheet_id = grid.sheet_id;
        let before = grid.merges.len();
        grid.merges
            .retain(|m| !(m.contains(r1, c1) || m.contains(r2, c2)));
        self.pending_batch.queue_unmerge(sheet_id, r1, c1, r2, c2);
        self.last_edit_at = Some(Instant::now());
        grid.merges.len() != before
    }
}

fn reapply_pending_cell_values_preserving_loaded_rows(
    grid: &mut WorksheetGrid,
    pending: &SheetPendingBatch,
    failed: Option<&SheetPendingBatch>,
) {
    let saved_loaded_rows = grid.loaded_rows;
    if let Some(f) = failed {
        for ((sheet_title, r, c), raw) in &f.cell_values {
            if *sheet_title == grid.title {
                apply_local_cell_edit(grid.cell_mut(*r, *c), raw);
            }
        }
    }
    for ((sheet_title, r, c), raw) in &pending.cell_values {
        if *sheet_title == grid.title {
            apply_local_cell_edit(grid.cell_mut(*r, *c), raw);
        }
    }
    grid.loaded_rows = saved_loaded_rows;
}

fn queue_restore_format(
    batch: &mut SheetPendingBatch,
    sheet_id: i64,
    r: usize,
    c: usize,
    fmt: Option<&CellFormat>,
) {
    let bold = fmt
        .and_then(|f| f.text_format.as_ref())
        .and_then(|t| t.bold)
        .unwrap_or(false);
    let italic = fmt
        .and_then(|f| f.text_format.as_ref())
        .and_then(|t| t.italic)
        .unwrap_or(false);
    let strike = fmt
        .and_then(|f| f.text_format.as_ref())
        .and_then(|t| t.strikethrough)
        .unwrap_or(false);
    let align = fmt.and_then(|f| f.horizontal_alignment.as_deref());
    let wrap = fmt.and_then(|f| f.wrap_strategy.as_deref());
    let bg = fmt
        .and_then(|f| {
            f.background_color_style
                .as_ref()
                .and_then(|s| s.rgb_color)
                .or(f.background_color)
        })
        .unwrap_or(RgbColor {
            red: 1.0,
            green: 1.0,
            blue: 1.0,
        });
    let mut format_obj = serde_json::Map::new();
    format_obj.insert(
        "textFormat".into(),
        serde_json::json!({ "bold": bold, "italic": italic, "strikethrough": strike }),
    );
    if let Some(a) = align {
        format_obj.insert("horizontalAlignment".into(), serde_json::json!(a));
    }
    if let Some(w) = wrap {
        format_obj.insert("wrapStrategy".into(), serde_json::json!(w));
    }
    format_obj.insert(
        "backgroundColor".into(),
        serde_json::json!({ "red": bg.red, "green": bg.green, "blue": bg.blue }),
    );
    format_obj.insert(
        "backgroundColorStyle".into(),
        serde_json::json!({ "rgbColor": { "red": bg.red, "green": bg.green, "blue": bg.blue } }),
    );
    batch.queue_repeat_cell_format(
        sheet_id,
        r,
        c,
        r,
        c,
        serde_json::Value::Object(format_obj),
        "userEnteredFormat.textFormat.bold,userEnteredFormat.textFormat.italic,userEnteredFormat.textFormat.strikethrough,userEnteredFormat.horizontalAlignment,userEnteredFormat.wrapStrategy,userEnteredFormat.backgroundColor,userEnteredFormat.backgroundColorStyle",
    );
}

// ---------------------------------------------------------------------------
// Frameless `SheetPage` Rendering
// ---------------------------------------------------------------------------

/// Render the full frameless `SheetPage` (2-line header + optional failed banner + formula bar +
/// optional 2-col Edit rail + frameless grid + 1-col divider + Wave 2 Comments sidebar + search bar).
#[allow(clippy::too_many_arguments)]
pub fn render_sheet_page(
    area: Rect,
    buf: &mut Buffer,
    state: &mut SheetPageState,
    spinner_tick: usize,
    is_light: bool,
    now: DateTime<Utc>,
    hyperlinks: &mut HyperlinkRegistry,
    inline_composer: Option<&mut CommentComposerModal>,
    ai_sidebar: Option<AiSidebarContext<'_>>,
) -> Option<(u16, u16)> {
    if area.height < 6 || area.width < 24 {
        return None;
    }

    let has_failed = state.failed_batch.is_some();
    let has_match_bar = state.search_query.is_some() && !state.search_matches.is_empty();
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // 2-line frameless header + tab pills
            Constraint::Length(if has_failed { 1 } else { 0 }), // sticky red error banner
            Constraint::Length(1), // contextual formula bar
            Constraint::Min(1),    // grid + optional comments sidebar
            Constraint::Length(if has_match_bar { 1 } else { 0 }), // bottom search match counter bar
        ])
        .split(area);

    render_sheet_header(v_chunks[0], buf, state, spinner_tick, is_light, hyperlinks);

    if let Some((_, err)) = &state.failed_batch {
        let br = v_chunks[1];
        let bst = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_RED)
            .add_modifier(Modifier::BOLD);
        for x in br.x..br.x + br.width {
            buf[(x, br.y)].set_symbol(" ").set_style(bst);
        }
        let suffix = "  [C-↵: Retry · C-q: Discard] ";
        let max_err = usize::from(br.width)
            .saturating_sub(suffix.len() + 18)
            .max(10);
        let msg = format!(
            " \u{f071} SAVE FAILED: {}{suffix}",
            truncate_str(err, max_err)
        );
        Paragraph::new(Line::from(Span::styled(msg, bst))).render(br, buf);
    }

    render_formula_bar(v_chunks[2], buf, state);

    let show_sidebar = state.pane_mode != SheetPaneMode::GridFull && area.width >= 64;
    let main_area = v_chunks[3];

    let (grid_outer, divider_x, sidebar_area) = if show_sidebar {
        let sb_pct = state.comments_width_pct.clamp(22, 46);
        let sb_w = ((u32::from(main_area.width) * u32::from(sb_pct)) / 100) as u16;
        let sb_w = sb_w.clamp(26, main_area.width.saturating_sub(32));
        let left_w = main_area.width.saturating_sub(sb_w + 1);
        let div_x = main_area.x + left_w;
        (
            Rect::new(main_area.x, main_area.y, left_w, main_area.height),
            Some(div_x),
            Some(Rect::new(div_x + 1, main_area.y, sb_w, main_area.height)),
        )
    } else {
        (main_area, None, None)
    };

    // 2-col colored left rail (`┃ `) in Editing mode!
    let grid_area = if state.editing && grid_outer.width > 14 {
        let rail_col = if state.failed_batch.is_some() {
            theme::MOCHA_RED
        } else if !state.pending_batch.is_empty() {
            theme::MOCHA_YELLOW
        } else {
            theme::MOCHA_GREEN
        };
        let rail_st = Style::default()
            .fg(rail_col)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD);
        for y in grid_outer.y..grid_outer.y + grid_outer.height {
            buf[(grid_outer.x, y)].set_symbol("┃").set_style(rail_st);
            buf[(grid_outer.x + 1, y)]
                .set_symbol(" ")
                .set_bg(Color::Reset);
        }
        Rect::new(
            grid_outer.x + 2,
            grid_outer.y,
            grid_outer.width - 2,
            grid_outer.height,
        )
    } else {
        grid_outer
    };

    state.grid_screen_rect = grid_area;
    render_grid(grid_area, buf, state, is_light, hyperlinks);

    if let Some(dx) = divider_x {
        let div_col = if state.pane_mode == SheetPaneMode::CommentsSplit {
            theme::MOCHA_BLUE
        } else {
            theme::MOCHA_SURFACE1
        };
        let div_st = Style::default().fg(div_col).bg(Color::Reset);
        for y in main_area.y..main_area.y + main_area.height {
            buf[(dx, y)].set_symbol("│").set_style(div_st);
        }
    }

    let mut inline_comment_cursor = None;
    if let Some(sb_rect) = sidebar_area {
        let cfg = state.comment_cfg;
        let selected_idx = state.comment_cursor;
        let focused = state.pane_mode == SheetPaneMode::CommentsSplit;
        let items = state.displayed_comments.clone();
        inline_comment_cursor = render_doc_comments_sidebar(
            sb_rect,
            buf,
            focused,
            &items,
            selected_idx,
            cfg,
            &mut state.comments_sidebar,
            now,
            inline_composer,
            ai_sidebar,
        );
    }

    // Persistent bottom search match bar `[1/5]`!
    if has_match_bar {
        let mr = v_chunks[4];
        let q = state.search_query.as_deref().unwrap_or("");
        let (cr, cc) = state
            .search_matches
            .get(state.search_match_idx)
            .copied()
            .unwrap_or((state.cursor_row, state.cursor_col));
        let bar = Line::from(vec![
            Span::styled(
                format!(
                    " [{}/{}] ",
                    state.search_match_idx + 1,
                    state.search_matches.len()
                ),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    " Search \"{q}\" · {} · n/N next/prev · Esc clear",
                    format_cell_a1(cr, cc)
                ),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT1)
                    .bg(theme::MOCHA_MANTLE),
            ),
        ]);
        for x in mr.x..mr.x + mr.width {
            buf[(x, mr.y)].set_symbol(" ").set_bg(theme::MOCHA_MANTLE);
        }
        buf.set_line(mr.x, mr.y, &bar, mr.width);
    }

    inline_comment_cursor
}

/// 2-Line Frameless Header:
/// - Line 0: `󰈛 ` + OSC 8 clickable title + `[M] Viewing`/`[M] Editing` pill + `[Read-Only]` +
///   `[= Formulas]` + `[● N unsaved · Ctrl+S]` / spinner + ` tab/total ([C] filter)`
/// - Line 1: auto-windowed rounded tab pills tinted by `tabColor` + `• [o] Tabs (N)`
fn render_sheet_header(
    area: Rect,
    buf: &mut Buffer,
    state: &SheetPageState,
    spinner_tick: usize,
    is_light: bool,
    hyperlinks: &mut HyperlinkRegistry,
) {
    let title_tag = hyperlinks.register(state.file.web_url());
    let (tab_open, total_open) = state.open_comment_counts();

    let mut l1 = vec![Span::raw(" ")];
    if state.file.starred {
        l1.push(Span::styled(
            "\u{f005} ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }
    l1.push(Span::styled(
        "\u{f021b} ",
        Style::default()
            .fg(theme::MOCHA_GREEN)
            .add_modifier(Modifier::BOLD),
    ));
    l1.push(Span::styled(
        truncate_str(
            &state.file.name,
            usize::from(area.width).saturating_sub(62).max(14),
        ),
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            .underline_color(title_tag),
    ));
    l1.push(Span::raw("  "));

    let (pill_txt, pill_bg) = if state.editing {
        if state.visual_anchor.is_some() {
            ("[M] Editing · VISUAL", theme::MOCHA_BLUE)
        } else {
            ("[M] Editing", theme::MOCHA_GREEN)
        }
    } else if state.visual_anchor.is_some() {
        ("VISUAL", theme::MOCHA_MAUVE)
    } else {
        ("[M] Viewing", theme::MOCHA_BLUE)
    };
    l1.push(Span::styled(PILL_LEFT, Style::default().fg(pill_bg)));
    l1.push(Span::styled(
        format!(" {pill_txt} "),
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(pill_bg)
            .add_modifier(Modifier::BOLD),
    ));
    l1.push(Span::styled(PILL_RIGHT, Style::default().fg(pill_bg)));

    if !state.can_edit() {
        l1.push(Span::raw(" "));
        l1.push(Span::styled(
            "[Read-Only]",
            Style::default().fg(theme::MOCHA_OVERLAY1),
        ));
    }
    if state.show_formulas {
        l1.push(Span::raw(" "));
        l1.push(Span::styled(
            "[= Formulas]",
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let unsaved = state.unsaved_count();
    if state.saving {
        const SPIN: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let ch = SPIN[spinner_tick % SPIN.len()];
        l1.push(Span::raw("  "));
        l1.push(Span::styled(
            format!("{ch} Saving..."),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    } else if unsaved > 0 && state.failed_batch.is_none() {
        l1.push(Span::raw("  "));
        l1.push(Span::styled(
            format!("[● {unsaved} unsaved · C-↵]"),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }

    l1.push(Span::raw("  "));
    let comment_lbl = if state.workbook.sheets.len() > 1 {
        format!(
            "[Tab] \u{f0e5} {tab_open}/{total_open} ([C] {})",
            state.comment_cfg.summary_label()
        )
    } else {
        format!(
            "[Tab] \u{f0e5} {total_open} ([C] {})",
            state.comment_cfg.summary_label()
        )
    };
    l1.push(Span::styled(comment_lbl, theme::subtext_style()));

    Paragraph::new(Line::from(l1)).render(Rect::new(area.x, area.y, area.width, 1), buf);

    if area.height < 2 {
        return;
    }

    // Line 1: Auto-windowed rounded tab pills + pinned right `• [o] Tabs (N)`
    let total_tabs = state.workbook.sheets.len();
    let right_hint = format!("•  [o] Tabs ({total_tabs}) ");
    let right_w = right_hint.width() as u16;
    let avail_w = usize::from(area.width.saturating_sub(right_w + 2));

    let mut l2 = vec![Span::raw(" ")];
    if total_tabs > 0 {
        let active_idx = state.workbook.active_sheet.min(total_tabs - 1);
        let mut start = active_idx;
        let mut end = active_idx;
        let pill_w = |idx: usize| -> usize {
            let t = &state.workbook.sheets[idx];
            2 + format!("{}: ", idx + 1).len() + truncate_str(&t.title, 22).width() + 1
        };
        let mut used = pill_w(active_idx) + 12;
        loop {
            let mut grew = false;
            if end + 1 < total_tabs {
                let w = pill_w(end + 1);
                if used + w <= avail_w {
                    end += 1;
                    used += w;
                    grew = true;
                }
            }
            if start > 0 {
                let w = pill_w(start - 1);
                if used + w <= avail_w {
                    start -= 1;
                    used += w;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }

        if start > 0 {
            l2.push(Span::styled(format!("‹ +{start} "), theme::dim_style()));
        }
        for (idx, sheet) in state
            .workbook
            .sheets
            .iter()
            .enumerate()
            .take(end + 1)
            .skip(start)
        {
            let active = idx == active_idx;
            let label = format!("{}: {}", idx + 1, truncate_str(&sheet.title, 22));
            let (bg, fg) = if active {
                (theme::MOCHA_GREEN, theme::MOCHA_CRUST)
            } else if let Some(tc) = sheet.tab_color {
                (theme::MOCHA_SURFACE0, brighten_tab_color(tc, is_light))
            } else {
                (theme::MOCHA_SURFACE0, theme::MOCHA_SUBTEXT0)
            };
            l2.push(Span::styled(PILL_LEFT, Style::default().fg(bg)));
            let mut st = Style::default().fg(fg).bg(bg);
            if active {
                st = st.add_modifier(Modifier::BOLD);
            }
            l2.push(Span::styled(label, st));
            l2.push(Span::styled(PILL_RIGHT, Style::default().fg(bg)));
            l2.push(Span::raw(" "));
        }
        let hidden_right = total_tabs.saturating_sub(end + 1);
        if hidden_right > 0 {
            l2.push(Span::styled(
                format!("+{hidden_right} ›"),
                theme::dim_style(),
            ));
        }
    }

    Paragraph::new(Line::from(l2)).render(
        Rect::new(area.x, area.y + 1, area.width.saturating_sub(right_w), 1),
        buf,
    );
    if right_w < area.width {
        let rx = area.x + area.width.saturating_sub(right_w);
        Paragraph::new(Line::from(Span::styled(right_hint, theme::subtext_style())))
            .render(Rect::new(rx, area.y + 1, right_w, 1), buf);
    }
}

/// Contextual Formula Bar:
/// - Cell/range badge (`A1` or `A1:C5`)
/// - Contextual badges (`[=]`, `[▾ Enter]`, `[☑ Space]`, `󰎞`, inline note preview ` ...`)
/// - Visual range live stats (`Count · Sum · Avg · Min · Max` or `Cells · Non-empty`)
fn render_formula_bar(area: Rect, buf: &mut Buffer, state: &SheetPageState) {
    let (r1, c1, r2, c2) = state.selection_bounds();
    let is_range = r1 != r2 || c1 != c2;
    let ref_label = if !is_range {
        format_cell_a1(r1, c1)
    } else {
        format!("{}:{}", format_cell_a1(r1, c1), format_cell_a1(r2, c2))
    };

    let mantle = Style::default().bg(theme::MOCHA_MANTLE);
    for x in area.x..area.x + area.width {
        buf[(x, area.y)].set_symbol(" ").set_style(mantle);
    }

    let mut spans = vec![
        Span::styled(
            format!(" {ref_label:<6} "),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(if state.editing {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_BLUE
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", mantle),
    ];

    if let Some(grid) = state.workbook.active() {
        let (ar, ac) = grid.anchor_of(state.cursor_row, state.cursor_col);
        let cell = grid.cell(ar, ac);
        let is_formula = cell.is_some_and(CellData::is_formula);
        let is_checkbox = cell.is_some_and(CellData::is_checkbox);
        let has_dropdown = cell.is_some_and(CellData::has_dropdown);
        let note_str = cell
            .and_then(|c| c.note.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if is_formula {
            spans.push(Span::styled(
                "[=] ",
                Style::default()
                    .fg(theme::MOCHA_TEAL)
                    .bg(theme::MOCHA_MANTLE)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                "fx ",
                Style::default()
                    .fg(theme::MOCHA_OVERLAY1)
                    .bg(theme::MOCHA_MANTLE)
                    .add_modifier(Modifier::ITALIC),
            ));
        }
        if has_dropdown {
            spans.push(Span::styled(
                "[▾ ↵] ",
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .bg(theme::MOCHA_MANTLE),
            ));
        }
        if is_checkbox && state.can_edit() {
            spans.push(Span::styled(
                "[☑ Space] ",
                Style::default()
                    .fg(theme::MOCHA_GREEN)
                    .bg(theme::MOCHA_MANTLE),
            ));
        }

        let val_single = grid.editable_value(ar, ac).replace('\n', " ⏎ ");
        spans.push(Span::styled(
            val_single,
            theme::text_style().bg(theme::MOCHA_MANTLE),
        ));

        if let Some(note) = note_str {
            let preview = truncate_str(&note.replace('\n', " "), 40);
            spans.push(Span::styled(
                format!("  \u{f039e} {preview}"),
                Style::default()
                    .fg(theme::MOCHA_TEAL)
                    .bg(theme::MOCHA_MANTLE)
                    .add_modifier(Modifier::ITALIC),
            ));
        }

        // Right-aligned Visual range stats (or count prefix)!
        let right_text = if is_range {
            format!(
                " {} ",
                grid.compute_selection_stats(r1, c1, r2, c2)
                    .format_summary()
            )
        } else if let Some(cnt) = state.count_prefix {
            format!(" {cnt} ")
        } else {
            String::new()
        };

        let rw = right_text.width() as u16;
        let left_w = area.width.saturating_sub(rw);
        buf.set_line(area.x, area.y, &Line::from(spans), left_w);
        if rw > 0 && rw < area.width {
            let rx = area.x + area.width - rw;
            let rst = if is_range {
                Style::default()
                    .fg(theme::MOCHA_SAPPHIRE)
                    .bg(theme::MOCHA_MANTLE)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD)
            };
            buf.set_line(rx, area.y, &Line::from(Span::styled(right_text, rst)), rw);
        }
    }
}

/// Frameless grid renderer supporting frozen rows + frozen cols + heavy blue rules + multi-line
/// wrapped rows (up to `MAX_WRAP_LINES_PER_ROW`) + `|` dividers + zero-height `UNDERLINED`
/// bottom borders + collision-safe overflow + rich cells + live search highlights!
fn render_grid(
    area: Rect,
    buf: &mut Buffer,
    state: &mut SheetPageState,
    is_light: bool,
    hyperlinks: &mut HyperlinkRegistry,
) {
    state.active_cell_screen_rect = None;
    if area.height < 3 || area.width < 14 {
        return;
    }

    let focused = state.pane_mode != SheetPaneMode::CommentsSplit;
    let Some(grid) = state.workbook.active() else {
        return;
    };

    let row_num_w = 5usize; // e.g. " 123 "
    let grid_w = (area.width as usize).saturating_sub(row_num_w + 1);
    let col_widths = grid.compute_col_widths(grid_w);
    state.last_col_widths = col_widths.clone();
    let Some(grid) = state.workbook.active() else {
        return;
    };

    let frozen_cols = grid.frozen_cols.min(grid.total_cols).min(6);
    let frozen_rows = grid
        .frozen_rows
        .min((area.height as usize).saturating_sub(4) / 2);

    // Compute visible frozen columns + visible scrolled columns!
    let mut frozen_vis_cols: Vec<usize> = Vec::new();
    let mut frozen_used_w = 0usize;
    for (c, &w) in col_widths.iter().enumerate().take(frozen_cols) {
        if w == 0 {
            continue;
        }
        if frozen_used_w + w + 1 > grid_w / 2 && !frozen_vis_cols.is_empty() {
            break;
        }
        frozen_vis_cols.push(c);
        frozen_used_w += w + 1;
    }

    let scroll_avail_w = grid_w.saturating_sub(frozen_used_w);
    if state.scroll_col < frozen_cols {
        state.scroll_col = frozen_cols;
    }
    if state.cursor_col >= frozen_cols {
        if state.cursor_col < state.scroll_col {
            state.scroll_col = state.cursor_col;
        }
        let mut sc_vis = compute_visible_cols(&col_widths, state.scroll_col, scroll_avail_w);
        while sc_vis.last().copied().unwrap_or(0) < state.cursor_col
            && state.scroll_col < state.cursor_col
        {
            state.scroll_col += 1;
            while state.scroll_col < state.cursor_col && grid.is_col_hidden(state.scroll_col) {
                state.scroll_col += 1;
            }
            sc_vis = compute_visible_cols(&col_widths, state.scroll_col, scroll_avail_w);
        }
    }
    let scroll_vis_cols = compute_visible_cols(&col_widths, state.scroll_col, scroll_avail_w);
    let mut visible_cols = frozen_vis_cols.clone();
    let frozen_split_idx = visible_cols.len();
    visible_cols.extend(scroll_vis_cols.iter().copied());

    // Detect off-screen populated columns on left (`‹`) and right (`›`)!
    let has_left_hidden = scroll_vis_cols.first().is_some_and(|&first_c| {
        first_c > frozen_cols
            && (frozen_cols..first_c).any(|c| {
                !grid.is_col_hidden(c)
                    && grid
                        .rows
                        .iter()
                        .take(120)
                        .any(|rw| rw.get(c).is_some_and(|cd| !cd.is_empty()))
            })
    });
    let last_pop_col = grid.last_populated_col();
    let has_right_hidden = visible_cols
        .last()
        .is_some_and(|&last_c| last_c < last_pop_col);

    // Search match set & commented cell set for O(1) lookup
    let search_set: HashSet<(usize, usize)> = state.search_matches.iter().copied().collect();
    let active_search_cell = state.search_matches.get(state.search_match_idx).copied();
    let commented_cells: HashSet<(usize, usize)> =
        state.comment_anchors.values().copied().collect();
    let last_pop_row = grid.last_populated_row();

    let (sel_r1, sel_c1, sel_r2, sel_c2) = state.selection_bounds();
    let has_visual = state.visual_anchor.is_some();

    // Helper: compute wrapped display height (1..=MAX_WRAP_LINES_PER_ROW) for any row `r`
    let row_visual_height = |r: usize| -> usize {
        if !state.wrap_cells {
            return 1;
        }
        let mut h = 1usize;
        for (vi, &c) in visible_cols.iter().enumerate() {
            let mut w = col_widths[c];
            if w <= 2 {
                continue;
            }
            if let Some(m) = grid.merge_at(r, c) {
                if !m.is_top_left(r, c) {
                    continue;
                }
                let mut span = 1usize;
                let allow_cross_freeze = state.scroll_col == frozen_cols;
                while vi + span < visible_cols.len()
                    && visible_cols[vi + span] < m.end_column_index
                    && (allow_cross_freeze
                        || ((vi < frozen_split_idx) == (vi + span < frozen_split_idx)))
                {
                    w += 1 + col_widths[visible_cols[vi + span]];
                    span += 1;
                }
            }
            if let Some(cell) = grid.cell(r, c) {
                // Dropdown pills render as single-line rounded chips `▾ Value`, never wrapped.
                if cell.has_dropdown() && !state.show_formulas {
                    continue;
                }
                let txt = cell_render_text(cell, state.show_formulas);
                if !txt.is_empty() {
                    let lines = wrap_cell_text(&txt, w.saturating_sub(2), MAX_WRAP_LINES_PER_ROW);
                    h = h.max(lines.len());
                }
            }
        }
        h.clamp(1, MAX_WRAP_LINES_PER_ROW)
    };

    // 1. Render Column Header Row (A, B, C...) highlighting full Visual range + `‹`/`›` markers!
    let header_bg = theme::MOCHA_MANTLE;
    let mut header_spans = vec![Span::styled(
        if has_left_hidden {
            format!("{:>width$}‹", "", width = row_num_w.saturating_sub(1))
        } else {
            format!("{:>row_num_w$}", "")
        },
        Style::default()
            .fg(if has_left_hidden {
                theme::MOCHA_BLUE
            } else {
                theme::MOCHA_OVERLAY1
            })
            .bg(header_bg)
            .add_modifier(Modifier::BOLD),
    )];
    header_spans.push(Span::styled(
        "│",
        Style::default().fg(theme::SHEET_GRID_LINE).bg(header_bg),
    ));

    for (vi, &c) in visible_cols.iter().enumerate() {
        let w = col_widths[c];
        let letters = col_index_to_letters(c);
        let in_sel_col = c >= sel_c1 && c <= sel_c2;
        let is_cur_col = c == state.cursor_col;
        let st = if is_cur_col && focused {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(theme::SHEET_HEADER_ACTIVE_BG)
                .add_modifier(Modifier::BOLD)
        } else if in_sel_col && has_visual {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(theme::SHEET_HEADER_ACTIVE_BG)
                .add_modifier(Modifier::BOLD)
        } else if vi < frozen_split_idx {
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(theme::SHEET_FROZEN_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme::MOCHA_SUBTEXT1)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD)
        };
        let pad_l = w.saturating_sub(letters.len()) / 2;
        let pad_r = w.saturating_sub(letters.len() + pad_l);
        header_spans.push(Span::styled(
            format!("{}{letters}{}", " ".repeat(pad_l), " ".repeat(pad_r)),
            st,
        ));

        let is_freeze_div = frozen_split_idx > 0 && vi + 1 == frozen_split_idx;
        let sep_st = if is_freeze_div {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::SHEET_GRID_LINE).bg(header_bg)
        };
        header_spans.push(Span::styled(
            if is_freeze_div {
                "┃"
            } else if vi + 1 == visible_cols.len() && has_right_hidden {
                "›"
            } else {
                "│"
            },
            if vi + 1 == visible_cols.len() && has_right_hidden {
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(header_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                sep_st
            },
        ));
    }
    Paragraph::new(Line::from(header_spans))
        .style(Style::default().bg(header_bg))
        .render(Rect::new(area.x, area.y, area.width, 1), buf);

    // Helper closure to draw a horizontal rule (header separator, heavy blue freeze rule, or
    // subtle wrapped-row divider).
    let draw_h_rule = |buf: &mut Buffer, y: u16, heavy_blue: bool| {
        let (h_ch, v_cross, f_cross, col) = if heavy_blue {
            ("━", "┿", "╋", theme::MOCHA_BLUE)
        } else {
            ("─", "┼", "╂", theme::SHEET_GRID_LINE)
        };
        let st = Style::default().fg(col).bg(Color::Reset);
        let mut x = area.x;
        let max_x = area.x + area.width;
        for _ in 0..row_num_w {
            if x >= max_x {
                return;
            }
            buf[(x, y)].set_symbol(h_ch).set_style(st);
            x += 1;
        }
        if x < max_x {
            buf[(x, y)].set_symbol(v_cross).set_style(st);
            x += 1;
        }
        for (vi, &c) in visible_cols.iter().enumerate() {
            let w = col_widths[c];
            for _ in 0..w {
                if x >= max_x {
                    return;
                }
                buf[(x, y)].set_symbol(h_ch).set_style(st);
                x += 1;
            }
            if x < max_x {
                let is_f = frozen_split_idx > 0 && vi + 1 == frozen_split_idx;
                let jst = if is_f {
                    Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset)
                } else {
                    st
                };
                buf[(x, y)]
                    .set_symbol(if is_f { f_cross } else { v_cross })
                    .set_style(jst);
                x += 1;
            }
        }
    };

    // 1b. Crisp 1-line `─┼─` horizontal separator under column headers (A │ B │ C)
    let mut y_cursor = area.y + 1;
    let y_limit = area.y + area.height;
    if y_cursor < y_limit {
        draw_h_rule(buf, y_cursor, false);
        y_cursor += 1;
    }

    // Reserve rows for frozen rows (+ 1 heavy blue rule if frozen_rows > 0)
    let mut frozen_screen_rows: Vec<(usize, usize)> = Vec::new();
    let mut frozen_lines_used = 0usize;
    for r in 0..frozen_rows {
        if grid.is_row_hidden(r) {
            continue;
        }
        let rh = row_visual_height(r);
        if y_cursor + (rh as u16) + 2 > y_limit {
            break;
        }
        frozen_screen_rows.push((r, rh));
        frozen_lines_used += rh;
    }
    let has_frozen_rule = !frozen_screen_rows.is_empty();
    let data_y_start = y_cursor + frozen_lines_used as u16 + u16::from(has_frozen_rule);
    let data_lines_avail = usize::from(y_limit.saturating_sub(data_y_start));
    state.view_rows = data_lines_avail.max(1);

    // Always keep scrollable viewport starting at or after frozen rows (never duplicate frozen rows!)
    if state.scroll_row < frozen_rows {
        state.scroll_row = frozen_rows;
    }
    // Tall-row cursor visibility math: ensure active cursor row's FULL height fits in viewport!
    if state.cursor_row >= frozen_rows && data_lines_avail > 0 {
        if state.cursor_row < state.scroll_row {
            state.scroll_row = state.cursor_row;
        } else {
            // Advance scroll_row until cursor_row + its wrapped height fits inside data_lines_avail
            loop {
                let mut used = 0usize;
                let mut reached = false;
                for r in state.scroll_row..=state.cursor_row {
                    if grid.is_row_hidden(r) {
                        continue;
                    }
                    let rh = row_visual_height(r);
                    let div = usize::from(
                        state.show_row_dividers
                            && state.wrap_cells
                            && rh > 1
                            && r < state.cursor_row,
                    );
                    used += rh + div;
                    if r == state.cursor_row {
                        reached = true;
                    }
                }
                if reached && used <= data_lines_avail {
                    break;
                }
                if state.scroll_row >= state.cursor_row {
                    break;
                }
                state.scroll_row += 1;
                while state.scroll_row < state.cursor_row && grid.is_row_hidden(state.scroll_row) {
                    state.scroll_row += 1;
                }
            }
        }
    }

    // Build ordered list of visible rows to render: (row_idx, row_height, is_frozen, is_first_data_row)
    let mut rows_to_draw: Vec<(usize, usize, bool, bool)> = Vec::new();
    for (r, rh) in frozen_screen_rows {
        rows_to_draw.push((r, rh, true, false));
    }
    let mut used_data = 0usize;
    let mut r = state.scroll_row;
    let mut first_data = true;
    while r < grid.total_rows && used_data < data_lines_avail {
        if grid.is_row_hidden(r) {
            r += 1;
            continue;
        }
        let rh = row_visual_height(r);
        let avail_rem = data_lines_avail.saturating_sub(used_data);
        let eff_rh = rh.min(avail_rem).max(1);
        rows_to_draw.push((r, eff_rh, false, first_data));
        first_data = false;
        used_data += eff_rh;
        if state.show_row_dividers && state.wrap_cells && eff_rh > 1 && used_data < data_lines_avail
        {
            used_data += 1;
        }
        r += 1;
    }

    // Track zebra data row counter
    let mut drew_freeze_rule = false;

    for (idx_in_list, &(row_idx, rh, is_frozen, is_first_data_row)) in
        rows_to_draw.iter().enumerate()
    {
        if !is_frozen && has_frozen_rule && !drew_freeze_rule {
            if y_cursor < y_limit {
                draw_h_rule(buf, y_cursor, true);
                y_cursor += 1;
            }
            drew_freeze_rule = true;
        }
        if y_cursor >= y_limit {
            break;
        }

        let in_sel_row = row_idx >= sel_r1 && row_idx <= sel_r2;
        let is_cur_row = row_idx == state.cursor_row;
        let row_num_st = if is_cur_row && focused {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(theme::SHEET_HEADER_ACTIVE_BG)
                .add_modifier(Modifier::BOLD)
        } else if in_sel_row && has_visual {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(theme::SHEET_HEADER_ACTIVE_BG)
                .add_modifier(Modifier::BOLD)
        } else if is_frozen {
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(theme::SHEET_FROZEN_BG)
        } else {
            Style::default().fg(theme::MOCHA_OVERLAY1).bg(Color::Reset)
        };

        // Pre-compute wrapped sublines & overflow per column for this row
        let mut overflow_remaining = String::new();
        let mut overflow_style = Style::default();
        let mut overflow_from_frozen = false;

        // Render `rh` terminal sublines for `row_idx`
        for sub_y in 0..rh {
            let y = y_cursor + sub_y as u16;
            if y >= y_limit {
                break;
            }
            let is_last_subline = sub_y + 1 == rh;

            let row_lbl = if sub_y == 0 {
                format!("{:>width$} ", row_idx + 1, width = row_num_w - 1)
            } else {
                " ".repeat(row_num_w)
            };
            let mut spans = vec![
                Span::styled(row_lbl, row_num_st),
                Span::styled("│", Style::default().fg(theme::SHEET_GRID_LINE)),
            ];

            let mut cur_screen_x = area.x + (row_num_w + 1) as u16;
            if sub_y > 0 {
                overflow_remaining.clear();
            }

            let mut vi = 0usize;
            while vi < visible_cols.len() {
                let c = visible_cols[vi];
                let w = col_widths[c];
                let in_frozen_col = vi < frozen_split_idx;

                // Stop overflow at freeze boundary!
                if !in_frozen_col && overflow_from_frozen {
                    overflow_remaining.clear();
                }

                // Merge span across visible columns (preserving horizontal merges cleanly,
                // spanning across the freeze bar when unscrolled so top banners render in 1 line!)
                let merge = grid.merge_at(row_idx, c);
                let mut span_cols = 1usize;
                let mut merged_w = w;
                if let Some(m) = merge {
                    let allow_cross_freeze = state.scroll_col == frozen_cols;
                    if c == m.start_column_index
                        || (vi == frozen_split_idx && c > m.start_column_index)
                    {
                        while vi + span_cols < visible_cols.len()
                            && visible_cols[vi + span_cols] < m.end_column_index
                            && (allow_cross_freeze
                                || (in_frozen_col == (vi + span_cols < frozen_split_idx)))
                        {
                            merged_w += 1 + col_widths[visible_cols[vi + span_cols]];
                            span_cols += 1;
                        }
                    }
                }

                // Vertical merge text preservation: if a tall merge starts ABOVE scroll_row and
                // we're on the first visible data row (`is_first_data_row`), display its anchor text!
                let (eff_r, eff_c, show_merge_text) = if let Some(m) = merge {
                    if m.is_top_left(row_idx, c) {
                        (row_idx, c, true)
                    } else if is_first_data_row
                        && !is_frozen
                        && m.start_row_index < state.scroll_row
                        && c == m.start_column_index
                    {
                        (m.start_row_index, m.start_column_index, true)
                    } else {
                        (m.start_row_index, m.start_column_index, false)
                    }
                } else {
                    (row_idx, c, true)
                };

                let cell_opt = grid.cell(eff_r, eff_c);
                let is_cursor = (row_idx == state.cursor_row && c == state.cursor_col)
                    || merge.is_some_and(|m| {
                        m.contains(state.cursor_row, state.cursor_col)
                            && m.is_top_left(eff_r, eff_c)
                            && show_merge_text
                    });
                let in_visual = has_visual
                    && row_idx >= sel_r1
                    && row_idx <= sel_r2
                    && c >= sel_c1
                    && c <= sel_c2;
                let is_search_hit = search_set.contains(&(row_idx, c));
                let is_active_search = active_search_cell == Some((row_idx, c));

                if is_cursor && sub_y == 0 {
                    let avail_w = (area.x + area.width).saturating_sub(cur_screen_x);
                    state.active_cell_screen_rect = Some(Rect::new(
                        cur_screen_x,
                        y,
                        (merged_w as u16).min(avail_w),
                        rh as u16,
                    ));
                }

                // Cell background (calibrated palette + exact HSL dark adaptation!)
                let is_zebra = !is_frozen
                    && row_idx <= last_pop_row
                    && c <= last_pop_col
                    && (row_idx % 2 == 1);
                let bg = if is_active_search && !is_cursor {
                    theme::MOCHA_PEACH
                } else if is_search_hit && !is_cursor {
                    theme::MOCHA_YELLOW
                } else if is_cursor && focused {
                    if state.editing {
                        theme::SHEET_ACTIVE_EDIT_CELL_BG
                    } else {
                        theme::SHEET_ACTIVE_CELL_BG
                    }
                } else if in_visual {
                    theme::SHEET_VISUAL_CELL_BG
                } else if let Some(rgb) = cell_opt.and_then(CellData::background_rgb) {
                    adapt_sheet_bg(rgb, is_light).unwrap_or(if is_frozen || in_frozen_col {
                        theme::SHEET_FROZEN_BG
                    } else if is_zebra {
                        theme::SHEET_ALT_ROW_BG
                    } else {
                        Color::Reset
                    })
                } else if is_frozen || in_frozen_col {
                    theme::SHEET_FROZEN_BG
                } else if is_zebra {
                    theme::SHEET_ALT_ROW_BG
                } else {
                    Color::Reset
                };

                // Cell foreground color & rich styles (chips, errors, links, brightened fg!)
                let chip = cell_opt.and_then(CellData::primary_chip);
                let url = cell_opt.and_then(CellData::primary_url);
                let is_err = cell_opt.is_some_and(CellData::is_error);
                let is_checkbox = cell_opt.is_some_and(CellData::is_checkbox);
                let has_dropdown = cell_opt.is_some_and(CellData::has_dropdown);

                let mut fg = if is_search_hit && !is_cursor {
                    theme::MOCHA_CRUST
                } else if is_err {
                    theme::MOCHA_RED
                } else if let Some(ch) = &chip {
                    match ch {
                        SheetCellChip::DocLink { .. } => theme::MOCHA_SAPPHIRE,
                        SheetCellChip::SheetLink { .. } => theme::MOCHA_GREEN,
                        SheetCellChip::WebLink { .. } => theme::MOCHA_SKY,
                        SheetCellChip::Person { .. } => theme::MOCHA_LAVENDER,
                    }
                } else if url.is_some() {
                    theme::MOCHA_SKY
                } else if is_checkbox {
                    if cell_opt.is_some_and(CellData::checkbox_checked) {
                        theme::MOCHA_GREEN
                    } else {
                        theme::MOCHA_OVERLAY2
                    }
                } else if let Some(fg_rgb) = cell_opt.and_then(CellData::foreground_rgb) {
                    brighten_for_dark_bg(fg_rgb, is_light).unwrap_or(theme::MOCHA_TEXT)
                } else if cell_opt.is_some_and(CellData::is_numeric) {
                    theme::MOCHA_PEACH
                } else if is_frozen || in_frozen_col {
                    theme::MOCHA_LAVENDER
                } else {
                    theme::MOCHA_TEXT
                };
                if is_cursor && focused && !is_err {
                    fg = theme::MOCHA_TEXT;
                }

                let mut st = Style::default().fg(fg).bg(bg);
                if is_frozen
                    || cell_opt.is_some_and(CellData::is_bold)
                    || is_cursor
                    || is_err
                    || is_search_hit
                {
                    st = st.add_modifier(Modifier::BOLD);
                }
                if cell_opt.is_some_and(CellData::is_italic) {
                    st = st.add_modifier(Modifier::ITALIC);
                }
                if cell_opt.is_some_and(CellData::is_strikethrough) {
                    st = st.add_modifier(Modifier::CROSSED_OUT);
                }
                if cell_opt.is_some_and(CellData::is_underline) || url.is_some() {
                    st = st.add_modifier(Modifier::UNDERLINED);
                }
                if let Some(u) = &url {
                    let tag = hyperlinks.register(u.clone());
                    st = st.underline_color(tag);
                }

                // Zero-height `effectiveFormat.borders` bottom border via `Modifier::UNDERLINED`
                // on the last subline (skipping internal merge boundaries)!
                if is_last_subline && url.is_none() {
                    let internal_merge_bottom =
                        merge.is_some_and(|m| row_idx + 1 < m.end_row_index);
                    if !internal_merge_bottom {
                        let own_bottom = cell_opt.is_some_and(CellData::has_bottom_border);
                        let next_top = grid
                            .cell(row_idx + 1, c)
                            .is_some_and(CellData::has_top_border);
                        if own_bottom || next_top {
                            st = st.add_modifier(Modifier::UNDERLINED);
                        }
                    }
                }

                // Compute text for this subline + collision-safe `Wrap:OFF` overflow!
                let raw_cell_text = if show_merge_text {
                    cell_opt
                        .map(|cd| cell_render_text(cd, state.show_formulas))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let cell_is_empty = raw_cell_text.is_empty();

                // In-cell badges on subline 0: comment (`` yellow) and/or note (`󰎞` teal).
                // Only draw badges that strictly fit within `merged_w` so later columns never shift!
                let want_comment_badge = sub_y == 0 && commented_cells.contains(&(row_idx, c));
                let want_note_badge = sub_y == 0
                    && show_merge_text
                    && cell_opt
                        .and_then(|cd| cd.note.as_deref())
                        .is_some_and(|n| !n.trim().is_empty());
                let mut badge_reserve = 0usize;
                let has_comment_badge = if want_comment_badge && merged_w >= badge_reserve + 2 {
                    badge_reserve += 2;
                    true
                } else {
                    false
                };
                let has_note_badge = if want_note_badge && merged_w >= badge_reserve + 2 {
                    badge_reserve += 2;
                    true
                } else {
                    false
                };
                let max_content_w = merged_w.saturating_sub(badge_reserve);
                let inner_w = merged_w.saturating_sub(2);
                let text_budget = inner_w.saturating_sub(badge_reserve).min(max_content_w);

                // Alignment
                let align_str = cell_opt.and_then(CellData::horizontal_alignment);
                let is_right_align = match align_str {
                    Some("RIGHT") => true,
                    Some("LEFT") | Some("CENTER") => false,
                    _ => cell_opt.is_some_and(CellData::is_numeric) && !cell_is_empty,
                };
                let is_center_align = matches!(align_str, Some("CENTER"));

                let use_dropdown_pill = has_dropdown
                    && !cell_is_empty
                    && sub_y == 0
                    && !state.show_formulas
                    && max_content_w >= 5;

                let mut is_overflow_receiver = false;
                let line_text = if max_content_w == 0 {
                    if !cell_is_empty {
                        overflow_remaining.clear();
                    }
                    String::new()
                } else if !cell_is_empty {
                    overflow_remaining.clear();
                    let eff_budget = if use_dropdown_pill {
                        // Reserve 2 cols for powerline `` + `` caps!
                        text_budget.saturating_sub(2).max(1)
                    } else {
                        text_budget.max(1).min(max_content_w)
                    };
                    if use_dropdown_pill {
                        truncate_str(&raw_cell_text.replace('\n', " "), eff_budget)
                    } else if has_dropdown && !state.show_formulas && sub_y > 0 {
                        String::new()
                    } else if state.wrap_cells {
                        let wrapped = wrap_cell_text(&raw_cell_text, eff_budget, rh);
                        let s = wrapped.get(sub_y).cloned().unwrap_or_default();
                        truncate_str(&s, max_content_w)
                    } else if sub_y == 0 {
                        let one_line = raw_cell_text.replace('\n', " ");
                        let can_overflow = merge.is_none()
                            && !cell_opt.is_some_and(CellData::is_clip_wrap)
                            && !is_right_align
                            && !is_center_align
                            && !cell_opt.is_some_and(CellData::is_numeric)
                            && !has_dropdown
                            && !is_checkbox
                            && one_line.width() > eff_budget;
                        if can_overflow {
                            let (fit, rest) = split_at_display_width(&one_line, eff_budget);
                            overflow_remaining = rest;
                            overflow_style = st;
                            overflow_from_frozen = in_frozen_col;
                            fit
                        } else {
                            truncate_str(&one_line, eff_budget)
                        }
                    } else {
                        String::new()
                    }
                } else if sub_y == 0 && !overflow_remaining.is_empty() && !state.wrap_cells {
                    // Collision-safe overflow check: stop before active, visual, merged, colored cell!
                    let blocked = is_cursor
                        || in_visual
                        || merge.is_some()
                        || cell_opt.is_some_and(CellData::has_colored_bg);
                    if blocked {
                        overflow_remaining.clear();
                        String::new()
                    } else {
                        is_overflow_receiver = true;
                        let (fit, rest) =
                            split_at_display_width(&overflow_remaining, max_content_w);
                        overflow_remaining = rest;
                        fit
                    }
                } else {
                    String::new()
                };

                let pill_extra_w = if use_dropdown_pill && !line_text.is_empty() {
                    2
                } else {
                    0
                };
                let tw = line_text.width() + pill_extra_w;
                let avail_pad = merged_w.saturating_sub(tw + badge_reserve);
                let (left_pad, right_pad) = if is_overflow_receiver {
                    (0, avail_pad)
                } else if is_right_align {
                    (avail_pad.saturating_sub(1), 1.min(avail_pad))
                } else if is_center_align {
                    let lp = avail_pad / 2;
                    (lp, avail_pad.saturating_sub(lp))
                } else {
                    let lp = 1.min(avail_pad);
                    (lp, avail_pad.saturating_sub(lp))
                };

                if left_pad > 0 {
                    spans.push(Span::styled(" ".repeat(left_pad), st));
                }
                if !line_text.is_empty() {
                    if use_dropdown_pill {
                        let base_val = cell_opt.map(CellData::display_value).unwrap_or_default();
                        let pill_bg = dropdown_semantic_color(&base_val);
                        spans.push(Span::styled(PILL_LEFT, Style::default().fg(pill_bg).bg(bg)));
                        spans.push(Span::styled(
                            line_text,
                            Style::default()
                                .fg(theme::MOCHA_CRUST)
                                .bg(pill_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::styled(
                            PILL_RIGHT,
                            Style::default().fg(pill_bg).bg(bg),
                        ));
                    } else {
                        let draw_st = if is_overflow_receiver {
                            overflow_style.bg(bg)
                        } else {
                            st
                        };
                        spans.push(Span::styled(line_text, draw_st));
                    }
                }
                if right_pad > 0 {
                    spans.push(Span::styled(" ".repeat(right_pad), st));
                }
                if has_comment_badge {
                    spans.push(Span::styled(
                        "\u{f0e5} ",
                        Style::default().fg(theme::MOCHA_YELLOW).bg(bg),
                    ));
                }
                if has_note_badge {
                    spans.push(Span::styled(
                        "\u{f039e} ",
                        Style::default().fg(theme::MOCHA_TEAL).bg(bg),
                    ));
                }

                // Vertical separator: heavy blue `┃` on freeze split, space if actively overflowing
                // into an unblocked empty neighbor, else subtle `SHEET_GRID_LINE` `│`!
                let is_freeze_div = frozen_split_idx > 0 && vi + span_cols == frozen_split_idx;
                let next_col = visible_cols.get(vi + span_cols).copied();
                let next_accepts_overflow = !is_freeze_div
                    && !overflow_remaining.is_empty()
                    && !state.wrap_cells
                    && next_col.is_some_and(|nc| {
                        let nc_cursor = row_idx == state.cursor_row && nc == state.cursor_col;
                        let nc_vis = has_visual
                            && row_idx >= sel_r1
                            && row_idx <= sel_r2
                            && nc >= sel_c1
                            && nc <= sel_c2;
                        let nc_merge = grid.merge_at(row_idx, nc).is_some();
                        let nc_cell = grid.cell(row_idx, nc);
                        let nc_empty = nc_cell.map(CellData::is_empty).unwrap_or(true);
                        let nc_colored = nc_cell.is_some_and(CellData::has_colored_bg);
                        !nc_cursor && !nc_vis && !nc_merge && nc_empty && !nc_colored
                    });

                if is_freeze_div {
                    spans.push(Span::styled(
                        "┃",
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .bg(Color::Reset)
                            .add_modifier(Modifier::BOLD),
                    ));
                } else if next_accepts_overflow {
                    spans.push(Span::styled(" ", Style::default().bg(bg)));
                } else {
                    spans.push(Span::styled(
                        "│",
                        Style::default().fg(theme::SHEET_GRID_LINE).bg(Color::Reset),
                    ));
                }

                cur_screen_x = cur_screen_x.saturating_add(merged_w as u16 + 1);
                vi += span_cols;
            }

            Paragraph::new(Line::from(spans)).render(Rect::new(area.x, y, area.width, 1), buf);
        }

        y_cursor += rh as u16;

        // Optional horizontal divider between wrapped multi-line rows (`|`)!
        if state.show_row_dividers
            && state.wrap_cells
            && rh > 1
            && !is_frozen
            && idx_in_list + 1 < rows_to_draw.len()
            && y_cursor < y_limit
        {
            draw_h_rule(buf, y_cursor, false);
            y_cursor += 1;
        }
    }
}

/// Semantic Mocha/Latte pill accent color for Google Sheets dropdown status chips.
pub fn dropdown_semantic_color(val: &str) -> Color {
    let lower = val.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "done"
            | "complete"
            | "completed"
            | "approved"
            | "pass"
            | "passed"
            | "yes"
            | "active"
            | "shipped"
            | "launched"
            | "ok"
            | "resolved"
            | "low"
            | "on track"
            | "green"
    ) {
        theme::MOCHA_GREEN
    } else if matches!(
        lower.as_str(),
        "in progress"
            | "wip"
            | "pending"
            | "review"
            | "in review"
            | "waiting"
            | "medium"
            | "draft"
            | "planning"
            | "todo"
            | "to do"
            | "yellow"
            | "amber"
            | "needs review"
    ) {
        theme::MOCHA_YELLOW
    } else if matches!(
        lower.as_str(),
        "blocked"
            | "fail"
            | "failed"
            | "no"
            | "rejected"
            | "cancelled"
            | "canceled"
            | "high"
            | "critical"
            | "urgent"
            | "error"
            | "at risk"
            | "overdue"
            | "red"
            | "p0"
    ) {
        theme::MOCHA_RED
    } else if matches!(lower.as_str(), "p1" | "warning" | "orange" | "paused") {
        theme::MOCHA_PEACH
    } else {
        theme::MOCHA_LAVENDER
    }
}

/// Format cell display text with Checkbox (`☑`/`☐`), Dropdown (`▾ Val`), Smart Chip icons, or raw
/// formula (`=`) when `show_formulas` is active!
fn cell_render_text(cell: &CellData, show_formulas: bool) -> String {
    if show_formulas && cell.is_formula() {
        return cell.editable_value();
    }
    if cell.is_checkbox() {
        return if cell.checkbox_checked() {
            "☑".to_string()
        } else {
            "☐".to_string()
        };
    }
    let base = cell.display_value();
    if let Some(chip) = cell.primary_chip() {
        let icon = match chip {
            SheetCellChip::DocLink { .. } => "\u{f0219} ",
            SheetCellChip::SheetLink { .. } => "\u{f021b} ",
            SheetCellChip::WebLink { .. } => "\u{f0339} ",
            SheetCellChip::Person { .. } => "@",
        };
        if !base.is_empty() {
            return format!("{icon}{base}");
        }
    }
    if cell.has_dropdown() && !base.is_empty() {
        return format!("▾ {base}");
    }
    base
}

/// Word-wrap cell text cleanly into up to `max_lines` terminal lines fitting `max_width`.
pub fn wrap_cell_text(text: &str, max_width: usize, max_lines: usize) -> Vec<String> {
    let w = max_width.max(1);
    let max_l = max_lines.max(1);
    let mut out: Vec<String> = Vec::new();

    for raw_line in text.split('\n') {
        if out.len() >= max_l {
            break;
        }
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in raw_line.split_inclusive(char::is_whitespace) {
            let ww = word.width();
            if cur_w > 0 && cur_w + ww > w {
                out.push(cur.trim_end().to_string());
                if out.len() >= max_l {
                    break;
                }
                cur.clear();
                cur_w = 0;
            }
            let trimmed = if cur_w == 0 { word.trim_start() } else { word };
            if trimmed.width() > w {
                for ch in trimmed.chars() {
                    let cw = ch.width().unwrap_or(1);
                    if cur_w + cw > w && cur_w > 0 {
                        out.push(cur.clone());
                        if out.len() >= max_l {
                            break;
                        }
                        cur.clear();
                        cur_w = 0;
                    }
                    cur.push(ch);
                    cur_w += cw;
                }
                if out.len() >= max_l {
                    break;
                }
            } else {
                cur.push_str(trimmed);
                cur_w += trimmed.width();
            }
        }
        if out.len() < max_l && (!cur.is_empty() || raw_line.is_empty()) {
            out.push(cur.trim_end().to_string());
        }
    }

    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn compute_visible_cols(col_widths: &[usize], start_col: usize, avail_w: usize) -> Vec<usize> {
    let mut cols = Vec::new();
    let mut used = 0usize;
    for (idx, &w) in col_widths.iter().enumerate().skip(start_col) {
        if w == 0 {
            continue;
        }
        let need = w + 1;
        if !cols.is_empty() && used + need > avail_w {
            break;
        }
        cols.push(idx);
        used += need;
    }
    if cols.is_empty() {
        if let Some(first_vis) = (start_col..col_widths.len()).find(|&i| col_widths[i] > 0) {
            cols.push(first_vis);
        }
    }
    cols
}

fn split_at_display_width(s: &str, max_w: usize) -> (String, String) {
    let mut left = String::new();
    let mut right = String::new();
    let mut w = 0usize;
    let mut split_done = false;
    for ch in s.chars() {
        if !split_done {
            let cw = ch.width().unwrap_or(0);
            if w + cw > max_w {
                split_done = true;
                right.push(ch);
            } else {
                left.push(ch);
                w += cw;
            }
        } else {
            right.push(ch);
        }
    }
    (left, right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::sheet::{
        BooleanCondition, ConditionValue, DataValidationRule, ExtendedValue, GridData,
        GridProperties, RowData, SheetPayload, SheetProperties, SpreadsheetProperties,
    };
    use crate::model::FileKind;

    fn sample_sheet_state() -> (DriveFile, GoogleSpreadsheet, SheetPageState) {
        let file = DriveFile {
            id: "sheet-1".into(),
            name: "OKRs".into(),
            mime_type: FileKind::Sheet.mime_type().into(),
            kind: FileKind::Sheet,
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
            capabilities: crate::model::DriveCapabilities {
                can_edit: true,
                can_comment: true,
                can_share: true,
                can_rename: true,
                can_trash: true,
            },
        };
        let ss = GoogleSpreadsheet {
            spreadsheet_id: "sheet-1".into(),
            properties: SpreadsheetProperties {
                title: "OKRs".into(),
                ..Default::default()
            },
            sheets: vec![SheetPayload {
                properties: SheetProperties {
                    sheet_id: 10,
                    title: "Q4".into(),
                    index: 0,
                    hidden: false,
                    grid_properties: GridProperties {
                        row_count: 10,
                        column_count: 4,
                        frozen_row_count: 0,
                        frozen_column_count: 0,
                    },
                    tab_color: None,
                    tab_color_style: None,
                },
                data: vec![GridData {
                    start_row: 0,
                    start_column: 0,
                    row_data: vec![RowData {
                        values: vec![
                            CellData {
                                formatted_value: Some("Done".into()),
                                data_validation: Some(DataValidationRule {
                                    condition: Some(BooleanCondition {
                                        condition_type: "ONE_OF_LIST".into(),
                                        values: vec![
                                            ConditionValue {
                                                user_entered_value: Some("Done".into()),
                                            },
                                            ConditionValue {
                                                user_entered_value: Some("Blocked".into()),
                                            },
                                        ],
                                    }),
                                    show_custom_ui: Some(true),
                                }),
                                note: Some("Shipped!".into()),
                                ..Default::default()
                            },
                            CellData {
                                formatted_value: Some("42".into()),
                                effective_value: Some(ExtendedValue {
                                    number_value: Some(42.0),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        ],
                    }],
                    row_metadata: vec![],
                    column_metadata: vec![],
                }],
                merges: vec![],
                basic_filter: None,
                charts: vec![],
            }],
        };
        let wb = WorkbookState::from_spreadsheet(&ss, None);
        let state = SheetPageState::new(file.clone(), wb, vec![], true, 0, 0);
        (file, ss, state)
    }

    #[test]
    fn wrap_cell_text_wraps_multiline_up_to_cap() {
        let lines = wrap_cell_text("alpha beta gamma delta epsilon zeta", 10, 4);
        assert!(lines.len() >= 2 && lines.len() <= 4);
        assert!(lines.iter().all(|l| l.width() <= 10));
    }

    #[test]
    fn update_workbook_in_place_preserves_live_state_and_pending_edits() {
        let (file, ss, mut state) = sample_sheet_state();
        state.editing = true;
        state.cursor_row = 3;
        state.cursor_col = 2;
        state.show_formulas = true;
        state
            .workbook
            .active_mut()
            .unwrap()
            .col_width_overrides
            .insert(1, 24);
        state.apply_cell_edits(vec![(0, 1, "99".into())]);
        assert_eq!(state.undo_stack.len(), 1);

        state.update_workbook_in_place(file, ss, Some(10), None);
        assert!(state.editing);
        assert_eq!((state.cursor_row, state.cursor_col), (3, 2));
        assert!(state.show_formulas);
        assert_eq!(state.undo_stack.len(), 1);
        assert_eq!(
            state.workbook.active().unwrap().col_width_overrides.get(&1),
            Some(&24)
        );
        // Live pending edit typed during reload was preserved onto the refreshed grid!
        assert_eq!(state.workbook.active().unwrap().display_value(0, 1), "99");
    }

    #[test]
    fn hyperlink_undo_redo_and_format_restore_preserves_wrap_and_default_alignment() {
        let (_, _, mut state) = sample_sheet_state();

        // 1. Hyperlink undo/redo
        state.apply_cell_hyperlink(0, 1, "Spec", "https://example.com");
        assert_eq!(
            state
                .workbook
                .active()
                .unwrap()
                .cell(0, 1)
                .unwrap()
                .hyperlink
                .as_deref(),
            Some("https://example.com")
        );
        assert!(state.undo());
        assert_eq!(state.workbook.active().unwrap().display_value(0, 1), "42");
        assert!(state
            .workbook
            .active()
            .unwrap()
            .cell(0, 1)
            .unwrap()
            .hyperlink
            .is_none());
        assert!(state.redo());
        assert_eq!(
            state
                .workbook
                .active()
                .unwrap()
                .cell(0, 1)
                .unwrap()
                .hyperlink
                .as_deref(),
            Some("https://example.com")
        );

        // 2. Format undo includes wrapStrategy & omits horizontalAlignment when None
        state.cursor_row = 0;
        state.cursor_col = 1;
        state.pending_batch.struct_requests.clear();
        state.apply_selection_format(crate::ui::modals::SheetFormatAction::ToggleWrap);
        state.pending_batch.struct_requests.clear();
        assert!(state.undo());
        let req = state.pending_batch.struct_requests.last().unwrap();
        let fields = req["repeatCell"]["fields"].as_str().unwrap();
        assert!(fields.contains("userEnteredFormat.wrapStrategy"));
        assert!(fields.contains("userEnteredFormat.horizontalAlignment"));
        // Original cell had horizontal_alignment == None, so horizontalAlignment is omitted (reset to auto)
        assert!(req["repeatCell"]["cell"]["userEnteredFormat"]
            .get("horizontalAlignment")
            .is_none());
    }

    #[test]
    fn render_grid_narrow_badges_dropdown_pills_and_header_separator() {
        let (_, _, mut state) = sample_sheet_state();
        state
            .workbook
            .active_mut()
            .unwrap()
            .col_width_overrides
            .insert(0, 12);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 14));
        let mut links = HyperlinkRegistry::new();
        render_sheet_page(
            Rect::new(0, 0, 80, 14),
            &mut buf,
            &mut state,
            0,
            false,
            Utc::now(),
            &mut links,
            None,
            None,
        );
        assert!(!state.last_col_widths.is_empty());
        assert_eq!(dropdown_semantic_color("Done"), theme::MOCHA_GREEN);
        assert_eq!(dropdown_semantic_color("In Progress"), theme::MOCHA_YELLOW);
        assert_eq!(dropdown_semantic_color("Blocked"), theme::MOCHA_RED);

        // Verify header separator (`─┼─`) is drawn right below column header row (y = 4: 2 header + 1 formula + 1 col header)
        let sep_row: String = (0..80).map(|x| buf[(x, 4)].symbol()).collect();
        assert!(
            sep_row.contains("─┼─"),
            "expected header separator rule, got: {sep_row}"
        );

        // Verify rounded dropdown pill (`▾ Done`) rendered on row 1 (y = 5)
        let data_row: String = (0..80).map(|x| buf[(x, 5)].symbol()).collect();
        assert!(
            data_row.contains("▾ Done"),
            "expected dropdown pill, got: {data_row}"
        );

        // Narrow column width (`merged_w = 2`) with note badge never panics or underflows!
        state
            .workbook
            .active_mut()
            .unwrap()
            .col_width_overrides
            .insert(0, 2);
        let mut small_buf = Buffer::empty(Rect::new(0, 0, 30, 10));
        render_sheet_page(
            Rect::new(0, 0, 30, 10),
            &mut small_buf,
            &mut state,
            0,
            false,
            Utc::now(),
            &mut links,
            None,
            None,
        );
    }

    #[test]
    fn update_workbook_in_place_preserves_live_tab_search_cursor_and_loaded_rows() {
        let (file, mut ss, _) = sample_sheet_state();
        ss.sheets[0].properties.grid_properties.row_count = 1000;
        ss.sheets.push(SheetPayload {
            properties: SheetProperties {
                sheet_id: 20,
                title: "Tab2".into(),
                index: 1,
                hidden: false,
                grid_properties: GridProperties {
                    row_count: 1000,
                    column_count: 4,
                    frozen_row_count: 0,
                    frozen_column_count: 0,
                },
                tab_color: None,
                tab_color_style: None,
            },
            data: vec![GridData {
                start_row: 0,
                start_column: 0,
                row_data: vec![
                    RowData {
                        values: vec![CellData {
                            formatted_value: Some("match_one".into()),
                            ..Default::default()
                        }],
                    },
                    RowData {
                        values: vec![CellData {
                            formatted_value: Some("match_two".into()),
                            ..Default::default()
                        }],
                    },
                ],
                row_metadata: vec![],
                column_metadata: vec![],
            }],
            merges: vec![],
            basic_filter: None,
            charts: vec![],
        });

        let wb = WorkbookState::from_spreadsheet(&ss, Some(20));
        let mut state = SheetPageState::new(file.clone(), wb, vec![], true, 1, 0);
        // Active `/` search at match_idx = 1, cursor on row 1
        state.search_query = Some("match".into());
        state.search_matches = vec![(0, 0), (1, 0)];
        state.search_match_idx = 1;
        state.cursor_row = 1;
        state.cursor_col = 0;

        // Pending edit at row 800 on Tab2 must NOT inflate `loaded_rows` past 2!
        state
            .pending_batch
            .queue_cell_value("Tab2", 800, 0, "high_row_edit");

        // Reload arrives with stale `gid = Some(10)` while user is on live Tab2 (sheet_id=20)!
        state.update_workbook_in_place(file, ss, Some(10), None);
        assert_eq!(state.workbook.active().unwrap().sheet_id, 20);
        assert_eq!((state.cursor_row, state.cursor_col), (1, 0));
        assert_eq!(state.search_match_idx, 1);
        assert_eq!(state.workbook.active().unwrap().loaded_rows, 2);
        assert_eq!(
            state.workbook.active().unwrap().display_value(800, 0),
            "high_row_edit"
        );
    }
}
