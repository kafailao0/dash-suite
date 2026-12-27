//! Google Sheets Viewer (`SheetPage`) with multi-tab bar, frozen headers, incremental row chunk
//! loading trigger, viewport-proportional column auto-fit, horizontal overflow, merged cells,
//! dark-mode-adapted cell fills, formula bar, Vim grid navigation, Visual range, and unified
//! Comments & Cell Notes sidebar.

use std::collections::HashMap;
use std::time::Instant;

use chrono::{DateTime, Utc};
use dash_ui::modals::LinkItem;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::model::sheet::{adapt_sheet_bg_to_dark, GridRange};
use crate::model::{CommentFilter, CommentSort, DriveComment, DriveFile, DriveUser};
use crate::sheets::a1::{col_index_to_letters, format_cell_a1, format_sheet_range_a1};
use crate::sheets::batch::SheetPendingBatch;
use crate::sheets::editor::{
    apply_local_cell_edit, FloatingCellEditor, SheetClipboard, SheetUndoGroup,
};
use crate::sheets::grid::WorkbookState;
use crate::ui::comments::{filter_and_sort_comments, render_comments_sidebar, DisplayComment};
use crate::ui::dashboard::truncate_str;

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

    // Grid cursor & viewport
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll_row: usize,
    pub scroll_col: usize,
    pub visual_anchor: Option<(usize, usize)>,
    pub wrap_cells: bool,

    // Search
    pub search_query: Option<String>,
    pub search_matches: Vec<(usize, usize)>,
    pub search_match_idx: usize,

    // Comments & Notes
    pub comments: Vec<DriveComment>,
    pub comment_filter: CommentFilter,
    pub comment_sort: CommentSort,
    pub comment_cursor: usize,
    pub comment_anchors: HashMap<String, (usize, usize)>,
    pub displayed_comments: Vec<DisplayComment>,
    pub chunk_in_flight: bool,

    // Editing, clipboard, undo/redo, and debounced batching
    pub cell_editor: FloatingCellEditor,
    pub clipboard: SheetClipboard,
    pub pending_batch: SheetPendingBatch,
    pub undo_stack: Vec<SheetUndoGroup>,
    pub redo_stack: Vec<SheetUndoGroup>,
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
            cursor_row: initial_row,
            cursor_col: initial_col,
            scroll_row: initial_row.saturating_sub(2),
            scroll_col: 0,
            visual_anchor: None,
            wrap_cells,
            search_query: None,
            search_matches: Vec::new(),
            search_match_idx: 0,
            comments,
            comment_filter: CommentFilter::Open,
            comment_sort: CommentSort::DocumentOrder,
            comment_cursor: 0,
            comment_anchors: HashMap::new(),
            displayed_comments: Vec::new(),
            chunk_in_flight: false,
            cell_editor: FloatingCellEditor::default(),
            clipboard: SheetClipboard::default(),
            pending_batch: SheetPendingBatch::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_edit_at: None,
            saving: false,
        };
        st.recompute_comment_views(None);
        st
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
        self.recompute_comment_views(me);
    }

    pub fn recompute_comment_views(&mut self, me: Option<&DriveUser>) {
        self.comment_anchors.clear();
        let mut order_map = HashMap::new();
        let mut label_map = HashMap::new();

        if let Some(grid) = self.workbook.active() {
            for comment in &self.comments {
                if let Some(quoted) = comment.quoted_text() {
                    let needle = quoted.to_ascii_lowercase();
                    'search: for (r_idx, row) in grid.rows.iter().enumerate() {
                        for (c_idx, cell) in row.iter().enumerate() {
                            let disp = cell.display_value();
                            if !disp.is_empty() && disp.to_ascii_lowercase().contains(&needle) {
                                self.comment_anchors
                                    .insert(comment.id.clone(), (r_idx, c_idx));
                                order_map.insert(comment.id.clone(), r_idx * 10_000 + c_idx);
                                label_map.insert(comment.id.clone(), format_cell_a1(r_idx, c_idx));
                                break 'search;
                            }
                        }
                    }
                }
            }
        }

        self.displayed_comments = filter_and_sort_comments(
            &self.comments,
            &order_map,
            &label_map,
            self.comment_filter,
            self.comment_sort,
            me,
        );
        if !self.displayed_comments.is_empty() {
            self.comment_cursor = self.comment_cursor.min(self.displayed_comments.len() - 1);
        } else {
            self.comment_cursor = 0;
        }
    }

    pub fn sync_cursor_to_comment(&mut self) {
        if let Some(dc) = self.displayed_comments.get(self.comment_cursor) {
            if let Some(&(r, c)) = self.comment_anchors.get(&dc.comment.id) {
                self.cursor_row = r;
                self.cursor_col = c;
            }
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

    pub fn move_cursor(&mut self, dr: isize, dc: isize) {
        let Some(grid) = self.workbook.active() else {
            return;
        };
        let max_r = grid.total_rows.saturating_sub(1);
        let max_c = grid.total_cols.saturating_sub(1);
        self.cursor_row = (self.cursor_row as isize + dr).clamp(0, max_r as isize) as usize;
        self.cursor_col = (self.cursor_col as isize + dc).clamp(0, max_c as isize) as usize;
    }

    pub fn switch_sheet(&mut self, idx: usize, me: Option<&DriveUser>) {
        if idx < self.workbook.sheets.len() {
            self.workbook.active_sheet = idx;
            self.cursor_row = 0;
            self.cursor_col = 0;
            self.scroll_row = 0;
            self.scroll_col = 0;
            self.visual_anchor = None;
            self.recompute_comment_views(me);
        }
    }

    pub fn selected_tsv_text(&self) -> String {
        let Some(grid) = self.workbook.active() else {
            return String::new();
        };
        let (r1, c1, r2, c2) = self.selection_bounds();
        let mut rows = Vec::new();
        for r in r1..=r2 {
            let mut cols = Vec::new();
            for c in c1..=c2 {
                cols.push(grid.display_value(r, c));
            }
            rows.push(cols.join("\t"));
        }
        rows.join("\n")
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

    /// Collect all explicit hyperlinks & URLs present in the active worksheet for `O` Link Picker.
    pub fn all_links(&self) -> Vec<LinkItem> {
        let mut links = Vec::new();
        if let Some(grid) = self.workbook.active() {
            for (r_idx, row) in grid.rows.iter().enumerate() {
                for (c_idx, cell) in row.iter().enumerate() {
                    if let Some(url) = &cell.hyperlink {
                        let label = cell.display_value();
                        let display = if label.is_empty() {
                            format!("{} — {}", format_cell_a1(r_idx, c_idx), url)
                        } else {
                            format!("{} — {}", format_cell_a1(r_idx, c_idx), label)
                        };
                        links.push(LinkItem::new(display, url.clone()));
                    }
                }
            }
        }
        links
    }

    pub fn full_plain_text(&self) -> String {
        let Some(grid) = self.workbook.active() else {
            return String::new();
        };
        let mut out = String::new();
        for row in &grid.rows {
            for cell in row {
                let v = cell.display_value();
                if !v.is_empty() {
                    out.push_str(&v);
                    out.push(' ');
                }
            }
            out.push('\n');
        }
        out
    }

    pub fn active_cell_note(&self) -> Option<(String, String)> {
        let grid = self.workbook.active()?;
        let note = grid.cell(self.cursor_row, self.cursor_col)?.note.as_ref()?;
        if note.trim().is_empty() {
            return None;
        }
        Some((
            format_cell_a1(self.cursor_row, self.cursor_col),
            note.clone(),
        ))
    }

    /// Yank active cell or Visual range into structured clipboard (raw formulas) and return TSV.
    pub fn yank_selection(&mut self) -> String {
        let Some(grid) = self.workbook.active() else {
            return String::new();
        };
        let (r1, c1, r2, c2) = self.selection_bounds();
        let mut cells = Vec::new();
        let mut tsv_rows = Vec::new();
        for r in r1..=r2 {
            let mut raw_row = Vec::new();
            let mut disp_row = Vec::new();
            for c in c1..=c2 {
                raw_row.push(grid.editable_value(r, c));
                disp_row.push(grid.display_value(r, c));
            }
            cells.push(raw_row);
            tsv_rows.push(disp_row.join("\t"));
        }
        self.clipboard = SheetClipboard {
            origin_row: r1,
            origin_col: c1,
            cells,
        };
        self.visual_anchor = None;
        tsv_rows.join("\n")
    }

    /// Apply one or more `(row, col, new_raw_value)` cell edits with undo tracking & batch queueing.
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
            let old_raw = grid.editable_value(r, c);
            if old_raw == new_raw {
                continue;
            }
            let cell = grid.cell_mut(r, c);
            apply_local_cell_edit(cell, &new_raw);
            self.pending_batch
                .queue_cell_value(sheet_title.clone(), r, c, new_raw.clone());
            undo_changes.push((r, c, old_raw, new_raw));
        }
        if !undo_changes.is_empty() {
            self.undo_stack.push(SheetUndoGroup {
                sheet_idx,
                changes: undo_changes,
            });
            self.redo_stack.clear();
            self.last_edit_at = Some(Instant::now());
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(group) = self.undo_stack.pop() else {
            return false;
        };
        if let Some(grid) = self.workbook.sheets.get_mut(group.sheet_idx) {
            let title = grid.title.clone();
            for (r, c, old_raw, _) in &group.changes {
                let cell = grid.cell_mut(*r, *c);
                apply_local_cell_edit(cell, old_raw);
                self.pending_batch
                    .queue_cell_value(title.clone(), *r, *c, old_raw.clone());
            }
            self.redo_stack.push(group);
            self.last_edit_at = Some(Instant::now());
            return true;
        }
        false
    }

    pub fn redo(&mut self) -> bool {
        let Some(group) = self.redo_stack.pop() else {
            return false;
        };
        if let Some(grid) = self.workbook.sheets.get_mut(group.sheet_idx) {
            let title = grid.title.clone();
            for (r, c, _, new_raw) in &group.changes {
                let cell = grid.cell_mut(*r, *c);
                apply_local_cell_edit(cell, new_raw);
                self.pending_batch
                    .queue_cell_value(title.clone(), *r, *c, new_raw.clone());
            }
            self.undo_stack.push(group);
            self.last_edit_at = Some(Instant::now());
            return true;
        }
        false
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

/// Render the full `SheetPage`: header + multi-tab bar + formula bar + grid + optional sidebar.
pub fn render_sheet_page(
    area: Rect,
    buf: &mut Buffer,
    state: &mut SheetPageState,
    now: DateTime<Utc>,
) {
    if area.height < 6 || area.width < 24 {
        return;
    }

    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title + sheet tabs
            Constraint::Length(1), // formula bar
            Constraint::Min(1),    // grid + optional sidebar
        ])
        .split(area);

    render_sheet_header_and_tabs(v_chunks[0], buf, state);
    render_formula_bar(v_chunks[1], buf, state);

    let show_sidebar = state.pane_mode != SheetPaneMode::GridFull && area.width >= 76;
    let (grid_area, sidebar_area) = if show_sidebar {
        let h_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(70), Constraint::Percentage(30)])
            .split(v_chunks[2]);
        (h_chunks[0], Some(h_chunks[1]))
    } else {
        (v_chunks[2], None)
    };

    render_grid(grid_area, buf, state);

    if let Some(sb) = sidebar_area {
        let note_pair = state.active_cell_note();
        let note_ref = note_pair.as_ref().map(|(r, n)| (r.as_str(), n.as_str()));
        render_comments_sidebar(
            sb,
            buf,
            state.pane_mode == SheetPaneMode::CommentsSplit,
            &state.displayed_comments,
            state.comment_cursor,
            state.comment_filter,
            state.comment_sort,
            None,
            note_ref,
            now,
        );
    }
}

fn render_sheet_header_and_tabs(area: Rect, buf: &mut Buffer, state: &SheetPageState) {
    let mode_pill = if state.visual_anchor.is_some() {
        (" VISUAL ", theme::MOCHA_MAUVE)
    } else {
        (" SHEET ", theme::MOCHA_GREEN)
    };

    let mut spans = vec![
        Span::styled(
            mode_pill.0,
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(mode_pill.1)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            state.file.name.clone(),
            theme::text_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled("  │ ", theme::border_style()),
    ];

    for (idx, sheet) in state.workbook.sheets.iter().enumerate() {
        let active = idx == state.workbook.active_sheet;
        let st = if active {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(theme::TINT_ACTIVE_TAB_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::dim_style()
        };
        spans.push(Span::styled(format!(" {} ", sheet.title), st));
        spans.push(Span::raw(" "));
    }

    if state.wrap_cells {
        spans.push(Span::styled(
            " [Wrap:On] ",
            Style::default().fg(theme::MOCHA_TEAL),
        ));
    }
    if state.saving {
        spans.push(Span::styled(
            " ↻ Saving... ",
            Style::default().fg(theme::MOCHA_YELLOW),
        ));
    } else if !state.pending_batch.is_empty() {
        spans.push(Span::styled(
            " ● Unsaved ",
            Style::default().fg(theme::MOCHA_PEACH),
        ));
    }

    Paragraph::new(Line::from(spans)).render(area, buf);
}

fn render_formula_bar(area: Rect, buf: &mut Buffer, state: &SheetPageState) {
    let (r1, c1, r2, c2) = state.selection_bounds();
    let ref_label = if r1 == r2 && c1 == c2 {
        format_cell_a1(r1, c1)
    } else {
        format!("{}:{}", format_cell_a1(r1, c1), format_cell_a1(r2, c2))
    };

    let (formula_text, has_note) = state
        .workbook
        .active()
        .map(|g| {
            let val = g.editable_value(state.cursor_row, state.cursor_col);
            let note = g
                .cell(state.cursor_row, state.cursor_col)
                .and_then(|c| c.note.as_deref())
                .map(|n| !n.trim().is_empty())
                .unwrap_or(false);
            (val, note)
        })
        .unwrap_or_default();

    let single_line_formula = formula_text.replace('\n', " ⏎ ");
    let mut spans = vec![
        Span::styled(
            format!(" {ref_label:<6} "),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_LAVENDER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " fx ",
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::ITALIC),
        ),
        Span::styled(single_line_formula, theme::text_style()),
    ];
    if has_note {
        spans.push(Span::styled(
            "  [󰎞 Note]",
            Style::default().fg(theme::MOCHA_YELLOW),
        ));
    }

    Paragraph::new(Line::from(spans))
        .style(Style::default().bg(theme::MOCHA_MANTLE))
        .render(area, buf);
}

fn render_grid(area: Rect, buf: &mut Buffer, state: &mut SheetPageState) {
    let focused = state.pane_mode != SheetPaneMode::CommentsSplit;
    let border_style = if focused {
        theme::focused_border_style()
    } else {
        theme::border_style()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(Color::Reset));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.height < 3 || inner.width < 12 {
        return;
    }

    let Some(grid) = state.workbook.active() else {
        return;
    };

    let row_num_w = 5usize; // e.g. " 123 "
    let grid_w = (inner.width as usize).saturating_sub(row_num_w + 1);
    let col_widths = grid.compute_col_widths(grid_w);

    let frozen_rows = grid
        .frozen_rows
        .min((inner.height as usize).saturating_sub(3) / 2);
    let data_rows_avail = (inner.height as usize).saturating_sub(1 + frozen_rows);

    // Keep scroll_row aligned with cursor_row (respecting frozen rows)
    if state.cursor_row >= frozen_rows && data_rows_avail > 0 {
        let min_scroll = frozen_rows;
        if state.scroll_row < min_scroll {
            state.scroll_row = min_scroll;
        }
        if state.cursor_row < state.scroll_row {
            state.scroll_row = state.cursor_row;
        } else if state.cursor_row >= state.scroll_row + data_rows_avail {
            state.scroll_row = state.cursor_row + 1 - data_rows_avail;
        }
    }

    // Keep scroll_col aligned with cursor_col
    if state.cursor_col < state.scroll_col {
        state.scroll_col = state.cursor_col;
    }
    let visible_cols = compute_visible_cols(&col_widths, state.scroll_col, grid_w);
    if let Some(&last_vis) = visible_cols.last() {
        if state.cursor_col > last_vis {
            // Advance scroll_col until cursor_col fits
            while state.scroll_col < state.cursor_col {
                state.scroll_col += 1;
                let vc = compute_visible_cols(&col_widths, state.scroll_col, grid_w);
                if vc.last().copied().unwrap_or(0) >= state.cursor_col {
                    break;
                }
            }
        }
    }
    let visible_cols = compute_visible_cols(&col_widths, state.scroll_col, grid_w);

    // 1. Render column header row (A, B, C...)
    let mut header_spans = vec![Span::styled(
        format!("{:>row_num_w$}│", ""),
        theme::dim_style().bg(theme::MOCHA_MANTLE),
    )];
    for &c in &visible_cols {
        let w = col_widths[c];
        let letters = col_index_to_letters(c);
        let is_cur_col = c == state.cursor_col;
        let st = if is_cur_col {
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme::MOCHA_SUBTEXT1)
                .bg(theme::MOCHA_MANTLE)
                .add_modifier(Modifier::BOLD)
        };
        let pad_l = w.saturating_sub(letters.len()) / 2;
        let pad_r = w.saturating_sub(letters.len() + pad_l);
        header_spans.push(Span::styled(
            format!("{}{letters}{}", " ".repeat(pad_l), " ".repeat(pad_r)),
            st,
        ));
        header_spans.push(Span::styled(
            "│",
            theme::border_style().bg(theme::MOCHA_MANTLE),
        ));
    }
    Paragraph::new(Line::from(header_spans))
        .render(Rect::new(inner.x, inner.y, inner.width, 1), buf);

    // Build ordered list of visible sheet rows: frozen rows first, then scrolled rows
    let mut display_rows: Vec<(usize, bool)> = Vec::new();
    for r in 0..frozen_rows {
        display_rows.push((r, true));
    }
    for offset in 0..data_rows_avail {
        let r = state.scroll_row + offset;
        if r < grid.total_rows {
            display_rows.push((r, false));
        }
    }

    let (sel_r1, sel_c1, sel_r2, sel_c2) = state.selection_bounds();

    for (screen_idx, &(r, is_frozen)) in display_rows.iter().enumerate() {
        let y = inner.y + 1 + screen_idx as u16;
        if y >= inner.y + inner.height {
            break;
        }
        let is_cur_row = r == state.cursor_row;
        let row_num_st = if is_cur_row {
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else if is_frozen {
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(theme::MOCHA_MANTLE)
        } else {
            theme::dim_style()
        };

        let mut row_spans = vec![
            Span::styled(
                format!("{:>width$} ", r + 1, width = row_num_w - 1),
                row_num_st,
            ),
            Span::styled("│", theme::border_style()),
        ];

        // Track horizontal overflow text from a previous non-wrapped cell into empty neighbors
        let mut overflow_remaining = String::new();
        let mut ci_pos = 0usize;
        while ci_pos < visible_cols.len() {
            let c = visible_cols[ci_pos];
            let w = col_widths[c];

            // Handle merged cells spanning multiple columns
            let merge = grid.merge_at(r, c);
            let mut span_cols = 1usize;
            let mut merged_w = w;
            if let Some(m) = merge {
                if m.is_top_left(r, c) {
                    while ci_pos + span_cols < visible_cols.len()
                        && visible_cols[ci_pos + span_cols] < m.end_column_index
                    {
                        merged_w += 1 + col_widths[visible_cols[ci_pos + span_cols]];
                        span_cols += 1;
                    }
                }
            }

            let cell_opt = grid.cell(r, c);
            let is_non_origin_merge = merge.map(|m| !m.is_top_left(r, c)).unwrap_or(false);
            let raw_text = if is_non_origin_merge {
                String::new()
            } else {
                cell_opt
                    .map(|cd| cd.display_value().replace('\n', " "))
                    .unwrap_or_default()
            };

            let cell_is_empty = raw_text.is_empty();
            let text_to_draw = if !cell_is_empty {
                overflow_remaining.clear();
                if !state.wrap_cells && raw_text.width() > merged_w.saturating_sub(1) {
                    let (fit, rest) = split_at_display_width(&raw_text, merged_w.saturating_sub(1));
                    overflow_remaining = rest;
                    fit
                } else {
                    truncate_str(&raw_text, merged_w.saturating_sub(1))
                }
            } else if !overflow_remaining.is_empty() && !state.wrap_cells {
                let (fit, rest) = split_at_display_width(&overflow_remaining, merged_w);
                overflow_remaining = rest;
                fit
            } else {
                String::new()
            };

            let is_cursor = r == state.cursor_row && c == state.cursor_col;
            let in_visual = state.visual_anchor.is_some()
                && r >= sel_r1
                && r <= sel_r2
                && c >= sel_c1
                && c <= sel_c2;

            let bg = if is_cursor && focused {
                theme::MOCHA_SURFACE1
            } else if in_visual {
                theme::TINT_SELECTION_BG
            } else if let Some(rgb) = cell_opt.and_then(|cd| cd.background_rgb()) {
                adapt_sheet_bg_to_dark(rgb).unwrap_or(if is_frozen {
                    theme::MOCHA_MANTLE
                } else {
                    Color::Reset
                })
            } else if is_frozen {
                theme::MOCHA_MANTLE
            } else {
                Color::Reset
            };

            let mut fg = if cell_opt.and_then(|cd| cd.hyperlink.as_ref()).is_some() {
                theme::MOCHA_SKY
            } else if cell_opt.map(|cd| cd.is_numeric()).unwrap_or(false) {
                theme::MOCHA_PEACH
            } else if is_frozen {
                theme::MOCHA_LAVENDER
            } else {
                theme::MOCHA_TEXT
            };

            if is_cursor && focused {
                fg = theme::MOCHA_TEXT;
            }

            let mut st = Style::default().fg(fg).bg(bg);
            if is_frozen || cell_opt.map(|cd| cd.is_bold()).unwrap_or(false) || is_cursor {
                st = st.add_modifier(Modifier::BOLD);
            }
            if cell_opt.map(|cd| cd.is_italic()).unwrap_or(false) {
                st = st.add_modifier(Modifier::ITALIC);
            }

            let has_note = cell_opt
                .and_then(|cd| cd.note.as_deref())
                .map(|n| !n.trim().is_empty())
                .unwrap_or(false);

            let is_right_aligned =
                cell_opt.map(|cd| cd.is_numeric()).unwrap_or(false) && !cell_is_empty;
            let padded = if is_right_aligned {
                let pad = merged_w.saturating_sub(text_to_draw.width() + 1);
                format!("{}{text_to_draw} ", " ".repeat(pad))
            } else {
                let pad = merged_w.saturating_sub(text_to_draw.width() + 1);
                format!(" {text_to_draw}{}", " ".repeat(pad))
            };

            // Note corner indicator if cell has a note
            if has_note && !padded.is_empty() {
                let without_last: String =
                    padded.chars().take(padded.chars().count() - 1).collect();
                row_spans.push(Span::styled(without_last, st));
                row_spans.push(Span::styled(
                    "◥",
                    Style::default().fg(theme::MOCHA_YELLOW).bg(bg),
                ));
            } else {
                row_spans.push(Span::styled(padded, st));
            }

            // Omit vertical divider between overflow source and empty overflow receiver
            let sep_char = if !overflow_remaining.is_empty()
                && ci_pos + span_cols < visible_cols.len()
                && grid
                    .cell(r, visible_cols[ci_pos + span_cols])
                    .map(|cd| cd.is_empty())
                    .unwrap_or(true)
            {
                " "
            } else {
                "│"
            };
            row_spans.push(Span::styled(sep_char, theme::border_style()));
            ci_pos += span_cols;
        }

        Paragraph::new(Line::from(row_spans)).render(Rect::new(inner.x, y, inner.width, 1), buf);
    }

    // Keep unused import clean
    let _ = format_sheet_range_a1;
}

fn compute_visible_cols(col_widths: &[usize], start_col: usize, avail_w: usize) -> Vec<usize> {
    let mut cols = Vec::new();
    let mut used = 0usize;
    for (idx, &w) in col_widths.iter().enumerate().skip(start_col) {
        let need = w + 1;
        if !cols.is_empty() && used + need > avail_w {
            break;
        }
        cols.push(idx);
        used += need;
    }
    if cols.is_empty() && start_col < col_widths.len() {
        cols.push(start_col);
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
