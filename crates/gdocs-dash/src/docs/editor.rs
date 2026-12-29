//! In-TUI WYSIWYG Vim Editor & Serialized `DocFlushState` Queue for Google Docs.
//!
//! Features:
//! - Full Vim engine (`Normal`, `Insert`, `VisualChar`, `VisualLine`) with counts (`1..9999`),
//!   composable operators (`d/c/y/>/<`), text objects (`iw/aw`, `iW/aW`, `ip/ap`, quotes, brackets),
//!   cross-paragraph motions, `f/F/t/T/;/,`, `{/}`, `(`/`)`, `%`, `-`/`+`/`|`, viewport-scaled
//!   paging (`Ctrl+u/d/b/f/PgUp/PgDn`), burst-coalesced Insert undo, rich yank/paste, and
//!   bracketed paste support.
//! - Atomic 1-UTF-16-unit SmartChip / FootnoteRef / InlineImage sentinels with 2-step Backspace
//!   safety (`armed_atomic_delete`).
//! - Scoped inline formatting (`Ctrl+B`/`I`/`\``/`K` strictly in Insert & Visual), Insert-mode
//!   inline Markdown auto-triggers (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`,
//!   `[label](url)`) with literal-text undo checkpoint, and block Markdown auto-triggers.
//! - Serialized `DocFlushState` queue with op coalescing and sticky error recovery (`failed_batch`)
//!   that NEVER clobbers keystrokes typed while a save RPC is in flight.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::terminal::copy_to_clipboard;
use serde_json::Value;

use crate::docs::ast::{DocBlock, ParsedDocTab, TableCellAst};
use crate::docs::diff_ot::{
    build_surgical_batch_requests, extract_editable_paragraphs, CharStyle, EditableParagraph,
    TableStructuralOp, ATOMIC_SENTINEL,
};

// ---------------------------------------------------------------------------
// Serialized Flush Queue (`DocFlushState`)
// ---------------------------------------------------------------------------

/// A single snapshotted flush batch queued or in flight against Google Docs `batchUpdate`.
#[derive(Debug, Clone)]
pub struct DocFlushBatch {
    pub id: u64,
    pub tab_idx: usize,
    pub tab_id: String,
    pub base_paragraphs: Vec<EditableParagraph>,
    pub target_paragraphs: Vec<EditableParagraph>,
    pub table_ops: Vec<TableStructuralOp>,
    pub requests: Vec<Value>,
    pub op_count: usize,
    pub force_no_rev: bool,
    pub needs_quiet_sync: bool,
}

/// Per-document serialized flush queue that prevents concurrent `batchUpdate` races, coalesces
/// queued typing batches, parks failed batches behind a sticky error banner, and guarantees live
/// keystrokes typed during an in-flight RPC are NEVER overwritten!
#[derive(Debug, Clone, Default)]
pub struct DocFlushState {
    next_batch_id: u64,
    pub in_flight: Option<DocFlushBatch>,
    pub queued: Vec<DocFlushBatch>,
    /// Parked failed batch `(batch, error_message)` — blocks out-of-order queued flushes and blocks
    /// exiting the document until retried (`Ctrl+S`) or explicitly discarded (`Ctrl+X`).
    pub failed_batch: Option<(DocFlushBatch, String)>,
}

impl DocFlushState {
    pub fn alloc_id(&mut self) -> u64 {
        self.next_batch_id += 1;
        self.next_batch_id
    }

    pub fn is_saving(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn has_failed(&self) -> bool {
        self.failed_batch.is_some()
    }

    pub fn has_pending_work(&self) -> bool {
        self.in_flight.is_some() || !self.queued.is_empty() || self.failed_batch.is_some()
    }

    pub fn unsaved_op_count(&self, live_dirty_ops: usize) -> usize {
        let failed = self
            .failed_batch
            .as_ref()
            .map(|(b, _)| b.op_count)
            .unwrap_or(0);
        let inflight = self.in_flight.as_ref().map(|b| b.op_count).unwrap_or(0);
        let queued: usize = self.queued.iter().map(|b| b.op_count).sum();
        failed + inflight + queued + live_dirty_ops
    }

    /// Enqueue a batch, coalescing consecutive pure-text/style batches cleanly.
    pub fn enqueue(&mut self, batch: DocFlushBatch) {
        if batch.requests.is_empty() && batch.table_ops.is_empty() {
            return;
        }
        if let Some(last) = self.queued.last_mut() {
            if last.tab_idx == batch.tab_idx
                && last.table_ops.is_empty()
                && batch.table_ops.is_empty()
            {
                let combined_reqs = build_surgical_batch_requests(
                    &last.base_paragraphs,
                    &batch.target_paragraphs,
                    &[],
                    Some(&last.tab_id),
                );
                last.target_paragraphs = batch.target_paragraphs;
                last.requests = combined_reqs;
                last.op_count += batch.op_count;
                last.force_no_rev |= batch.force_no_rev;
                return;
            }
        }
        self.queued.push(batch);
    }

    /// Pop the next batch to send if nothing is currently in flight and no failure is parked.
    pub fn take_next_dispatch(&mut self) -> Option<DocFlushBatch> {
        if self.in_flight.is_some() || self.failed_batch.is_some() {
            return None;
        }
        if self.queued.is_empty() {
            return None;
        }
        let next = self.queued.remove(0);
        self.in_flight = Some(next.clone());
        Some(next)
    }

    pub fn complete_in_flight_ok(&mut self) -> Option<DocFlushBatch> {
        self.in_flight.take()
    }

    pub fn complete_in_flight_err(&mut self, error: String) {
        if let Some(batch) = self.in_flight.take() {
            self.failed_batch = Some((batch, error));
        }
    }

    /// Retry the parked failed batch (`Ctrl+S`).
    pub fn retry_failed(&mut self, force_no_rev: bool) -> Option<DocFlushBatch> {
        if self.in_flight.is_some() {
            return None;
        }
        let (mut batch, _) = self.failed_batch.take()?;
        if force_no_rev {
            batch.force_no_rev = true;
        }
        self.in_flight = Some(batch.clone());
        Some(batch)
    }

    /// Discard the parked failed batch (`Ctrl+X` confirmed) along with dependent queued batches.
    pub fn discard_failed(&mut self) {
        self.failed_batch = None;
        self.queued.clear();
    }
}

// ---------------------------------------------------------------------------
// Editor Modes, Typing Style, Register & Actions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocEditorMode {
    Normal,
    Insert,
    VisualChar { anchor_p: usize, anchor_c: usize },
    VisualLine { anchor_p: usize },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveTypingStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
}

impl ActiveTypingStyle {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_any_active(&self) -> bool {
        self.bold || self.italic || self.strikethrough || self.code
    }
}

#[derive(Debug, Clone, Default)]
struct RegisterContent {
    text: String,
    linewise: bool,
    paragraphs: Vec<EditableParagraph>,
    char_styles: Vec<CharStyle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingOp {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    Goto,
    Replace,
    FindChar { forward: bool, till: bool },
    OpFindChar { op: char, forward: bool, till: bool },
    OpGoto { op: char },
    TextObject { op: char, inner: bool },
    VisualTextObject { inner: bool },
    VisualReplace,
}

#[derive(Debug, Clone)]
struct UndoSnapshot {
    paragraphs: Vec<EditableParagraph>,
    cursor_p: usize,
    cursor_c: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocEditorAction {
    None,
    /// `M` in Normal mode: flush dirty edits and return to Viewing mode.
    ToggleExitToViewing,
    /// `Ctrl+Q`: discard uncommitted edits (with confirmation if dirty) and return to Viewing.
    RequestDiscardAndExit,
    /// `Ctrl+S`: flush immediately and stay in Edit mode.
    RequestSaveNow,
    /// `Ctrl+X`: request discard of parked failed batch.
    RequestDiscardFailed,
    /// `Ctrl+K` in Insert or Visual: open 2-field Hyperlink Modal.
    OpenLinkModal {
        initial_text: String,
        initial_url: String,
        start_p: usize,
        start_c: usize,
        end_p: usize,
        end_c: usize,
    },
    /// `t` in Normal inside a table cell: open contextual 1-key Table Menu.
    OpenTableMenu {
        table_block_idx: usize,
        table_start_index: i64,
        row: usize,
        col: usize,
    },
    /// `t` in Visual spanning multiple cells in the same table: merge rectangle immediately.
    MergeVisualTableCells {
        table_block_idx: usize,
        table_start_index: i64,
        row: usize,
        col: usize,
        row_span: usize,
        col_span: usize,
    },
    /// `t` in Normal outside a table: open Insert Table (Rows × Cols) modal.
    OpenInsertTableModal,
    /// Passthrough `/` in Normal mode.
    PassthroughSearch,
    /// Passthrough `n` (`true`) / `N` (`false`) in Normal mode.
    PassthroughSearchNext(bool),
    /// Passthrough `*` (`true`) / `#` (`false`) in Normal mode.
    PassthroughWordSearch(bool),
    /// Passthrough `J` (`true`) / `K` (`false`) in Normal mode.
    PassthroughCommentStep(bool),
    Toast(String),
}

/// Complete state of the In-TUI WYSIWYG Google Docs Vim Editor.
#[derive(Debug, Clone)]
pub struct DocEditorState {
    pub tab_idx: usize,
    pub tab_id: String,
    /// Last server-committed snapshot corresponding to `paragraphs` before unqueued live edits.
    pub base_paragraphs: Vec<EditableParagraph>,
    /// Live working copy of all paragraphs (top-level + table cells).
    pub paragraphs: Vec<EditableParagraph>,
    /// Table structural ops not yet flushed.
    pub queued_table_ops: Vec<TableStructuralOp>,
    pub mode: DocEditorMode,
    pub cursor_p: usize,
    pub cursor_c: usize,
    pub desired_col: usize,
    pub view_height: usize,
    /// Active inline typing style in Insert mode (`Ctrl+B`/`I`/`\``).
    pub active_style: ActiveTypingStyle,
    /// 2-step Backspace/Delete arming state for atomic chips/footnotes/images: `(para_idx, char_pos)`.
    pub armed_atomic_delete: Option<(usize, usize)>,
    /// Locked table column widths captured when entering Edit Mode (keyed by table `stable_id`).
    pub locked_table_col_widths: HashMap<i64, Vec<usize>>,
    /// Display-line wrap jump hint: `(para_idx, char_col)` for `gj`/`gk` when populated by renderer.
    pub wrapped_line_map: Vec<(usize, usize, usize)>, // (para_idx, start_char, end_char)
    count_prefix: Option<usize>,
    op_count: Option<usize>,
    pending: Option<PendingOp>,
    last_find: Option<(bool, bool, char)>,
    yank_register: RegisterContent,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    in_insert_burst: bool,
    last_insert_at: Option<Instant>,
    pub dirty: bool,
    pub dirty_op_count: usize,
    pub edit_version: u64,
    pub last_edit_at: Option<Instant>,
    next_new_id: usize,
}

impl DocEditorState {
    pub fn from_tab(
        tab_idx: usize,
        tab: &ParsedDocTab,
        initial_paragraph_idx: usize,
        initial_char_col: usize,
        initial_mode: DocEditorMode,
        locked_table_col_widths: HashMap<i64, Vec<usize>>,
    ) -> Self {
        let mut paragraphs = extract_editable_paragraphs(tab);
        if paragraphs.is_empty() {
            let mut p = EditableParagraph::new_empty("new:0".to_string(), None);
            p.orig_start_index = Some(1);
            p.orig_end_index = Some(2);
            paragraphs.push(p);
        }
        let cursor_p = initial_paragraph_idx.min(paragraphs.len() - 1);
        let max_c = paragraphs[cursor_p].char_len();
        let cursor_c = if initial_mode == DocEditorMode::Insert {
            initial_char_col.min(max_c)
        } else {
            initial_char_col.min(max_c.saturating_sub(1))
        };
        // Clamp Visual anchor_p/anchor_c so carrying Visual from a trailing non-paragraph block never panics!
        let clamped_mode = match initial_mode {
            DocEditorMode::VisualChar { anchor_p, anchor_c } => {
                let ap = anchor_p.min(paragraphs.len() - 1);
                let ac = anchor_c.min(paragraphs[ap].char_len());
                DocEditorMode::VisualChar {
                    anchor_p: ap,
                    anchor_c: ac,
                }
            }
            DocEditorMode::VisualLine { anchor_p } => DocEditorMode::VisualLine {
                anchor_p: anchor_p.min(paragraphs.len() - 1),
            },
            other => other,
        };
        let base_paragraphs = paragraphs.clone();
        let mut st = Self {
            tab_idx,
            tab_id: tab.tab_id.clone(),
            base_paragraphs,
            paragraphs,
            queued_table_ops: Vec::new(),
            mode: clamped_mode,
            cursor_p,
            cursor_c,
            desired_col: cursor_c,
            view_height: 24,
            active_style: ActiveTypingStyle::default(),
            armed_atomic_delete: None,
            locked_table_col_widths,
            wrapped_line_map: Vec::new(),
            count_prefix: None,
            op_count: None,
            pending: None,
            last_find: None,
            yank_register: RegisterContent::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            in_insert_burst: initial_mode == DocEditorMode::Insert,
            last_insert_at: None,
            dirty: false,
            dirty_op_count: 0,
            edit_version: 1,
            last_edit_at: None,
            next_new_id: 1,
        };
        if initial_mode == DocEditorMode::Insert {
            st.push_undo();
        }
        st
    }

    pub fn mode_badge(&self) -> &'static str {
        match self.mode {
            DocEditorMode::Normal => "EDIT · NORMAL",
            DocEditorMode::Insert => "EDIT · INSERT",
            DocEditorMode::VisualChar { .. } => "EDIT · VISUAL",
            DocEditorMode::VisualLine { .. } => "EDIT · V-LINE",
        }
    }

    pub fn is_insert_mode(&self) -> bool {
        self.mode == DocEditorMode::Insert
    }

    pub fn is_visual_mode(&self) -> bool {
        matches!(
            self.mode,
            DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. }
        )
    }

    /// Pending operator/count pill shown in the bottom status bar (e.g., `"2d"`, `"di"`, `"f"`, `"g"`).
    pub fn pending_label(&self) -> String {
        let mut out = String::new();
        if let Some(c) = self.count_prefix {
            out.push_str(&c.to_string());
        }
        if let Some(op) = self.pending {
            match op {
                PendingOp::Delete => out.push('d'),
                PendingOp::Change => out.push('c'),
                PendingOp::Yank => out.push('y'),
                PendingOp::Indent => out.push('>'),
                PendingOp::Outdent => out.push('<'),
                PendingOp::Goto => out.push('g'),
                PendingOp::Replace => out.push('r'),
                PendingOp::FindChar { forward, till } => out.push(match (forward, till) {
                    (true, false) => 'f',
                    (false, false) => 'F',
                    (true, true) => 't',
                    (false, true) => 'T',
                }),
                PendingOp::OpFindChar { op, forward, till } => {
                    out.push(op);
                    if let Some(oc) = self.op_count {
                        out.push_str(&oc.to_string());
                    }
                    out.push(match (forward, till) {
                        (true, false) => 'f',
                        (false, false) => 'F',
                        (true, true) => 't',
                        (false, true) => 'T',
                    });
                }
                PendingOp::OpGoto { op } => {
                    out.push(op);
                    out.push('g');
                }
                PendingOp::TextObject { op, inner } => {
                    out.push(op);
                    out.push(if inner { 'i' } else { 'a' });
                }
                PendingOp::VisualTextObject { inner } => {
                    out.push(if inner { 'i' } else { 'a' });
                }
                PendingOp::VisualReplace => out.push('r'),
            }
        }
        if let Some(oc) = self.op_count {
            if !matches!(self.pending, Some(PendingOp::OpFindChar { .. })) {
                out.push_str(&oc.to_string());
            }
        }
        out
    }

    /// Snapshot current uncommitted delta into a [`DocFlushBatch`] and advance `base_paragraphs`
    /// optimistically to the snapshotted target so subsequent typing queues cleanly behind it!
    pub fn take_flush_batch(
        &mut self,
        batch_id: u64,
        force_no_rev: bool,
        needs_quiet_sync: bool,
    ) -> Option<DocFlushBatch> {
        let requests = build_surgical_batch_requests(
            &self.base_paragraphs,
            &self.paragraphs,
            &self.queued_table_ops,
            Some(&self.tab_id),
        );
        if requests.is_empty() && self.queued_table_ops.is_empty() {
            self.dirty = false;
            self.dirty_op_count = 0;
            self.last_edit_at = None;
            return None;
        }
        let batch = DocFlushBatch {
            id: batch_id,
            tab_idx: self.tab_idx,
            tab_id: self.tab_id.clone(),
            base_paragraphs: self.base_paragraphs.clone(),
            target_paragraphs: self.paragraphs.clone(),
            table_ops: std::mem::take(&mut self.queued_table_ops),
            requests,
            op_count: self.dirty_op_count.max(1),
            force_no_rev,
            needs_quiet_sync,
        };
        // Advance optimistic base to `target_paragraphs` so keystrokes typed while this batch is
        // in flight form a clean delta on top of it (and are NEVER wiped when it finishes)!
        self.base_paragraphs = self.paragraphs.clone();
        self.dirty = false;
        self.dirty_op_count = 0;
        self.last_edit_at = None;
        Some(batch)
    }

    /// Reconcile fresh server coordinates after a batch completes WITHOUT ever clobbering live
    /// keystrokes typed while the save RPC was in flight!
    pub fn on_batch_saved(
        &mut self,
        committed_target: &[EditableParagraph],
        refreshed_tab: Option<&ParsedDocTab>,
        has_more_queued: bool,
    ) {
        let Some(tab) = refreshed_tab else {
            return;
        };
        let fresh = extract_editable_paragraphs(tab);
        if fresh.is_empty() {
            return;
        }

        // Case 1: User typed nothing new while the batch was in flight (and no queued batches)
        if !has_more_queued && !self.dirty && self.paragraphs == committed_target {
            self.base_paragraphs = fresh.clone();
            self.paragraphs = fresh;
            self.cursor_p = self.cursor_p.min(self.paragraphs.len().saturating_sub(1));
            self.clamp_cursor_col();
            return;
        }

        // Case 2: User KEPT TYPING while the batch was in flight!
        // Preserve 100% of live `self.paragraphs` text/edits; ONLY refresh server UTF-16 anchor
        // coordinates on paragraphs that match committed base paragraphs!
        self.base_paragraphs = fresh.clone();
        let mut used_fresh = vec![false; fresh.len()];
        for lp in &mut self.paragraphs {
            // Try matching by exact key first, then by matching committed target content
            let matched_fresh = fresh
                .iter()
                .enumerate()
                .find(|(fi, fp)| !used_fresh[*fi] && fp.key == lp.key)
                .or_else(|| {
                    committed_target
                        .iter()
                        .position(|cp| cp.key == lp.key)
                        .and_then(|ci| {
                            let target_txt = &committed_target[ci].text;
                            fresh
                                .iter()
                                .enumerate()
                                .find(|(fi, fp)| !used_fresh[*fi] && &fp.text == target_txt)
                        })
                });
            if let Some((fi, fp)) = matched_fresh {
                used_fresh[fi] = true;
                lp.key = fp.key.clone();
                lp.orig_start_index = fp.orig_start_index;
                lp.orig_end_index = fp.orig_end_index;
                lp.table_cell = fp.table_cell;
            }
        }
        self.edit_version = self.edit_version.wrapping_add(1);
    }

    /// Fast local reconciliation after `documents.batchUpdate` succeeds WITHOUT an extra
    /// `documents.get` round-trip! Updates server UTF-16 anchor coordinates from deterministic
    /// `committed_with_indices` while preserving 100% of live keystrokes typed in flight.
    pub fn on_batch_saved_fast(
        &mut self,
        committed_with_indices: &[EditableParagraph],
        has_more_queued: bool,
    ) {
        if committed_with_indices.is_empty() {
            return;
        }
        if !has_more_queued
            && !self.dirty
            && self.paragraphs.len() == committed_with_indices.len()
            && self
                .paragraphs
                .iter()
                .zip(committed_with_indices.iter())
                .all(|(a, b)| a.content_eq(b))
        {
            self.base_paragraphs = committed_with_indices.to_vec();
            self.paragraphs = committed_with_indices.to_vec();
            self.cursor_p = self.cursor_p.min(self.paragraphs.len().saturating_sub(1));
            self.clamp_cursor_col();
            self.edit_version = self.edit_version.wrapping_add(1);
            return;
        }

        // User kept typing while batch was in flight: preserve live text/edits, update server
        // anchor indices on every matching paragraph!
        self.base_paragraphs = committed_with_indices.to_vec();
        let mut used = vec![false; committed_with_indices.len()];
        for lp in &mut self.paragraphs {
            let matched = committed_with_indices
                .iter()
                .enumerate()
                .find(|(fi, fp)| !used[*fi] && fp.key == lp.key);
            if let Some((fi, fp)) = matched {
                used[fi] = true;
                lp.key = fp.key.clone();
                lp.orig_start_index = fp.orig_start_index;
                lp.orig_end_index = fp.orig_end_index;
                lp.table_cell = fp.table_cell;
            }
        }
        self.edit_version = self.edit_version.wrapping_add(1);
    }

    /// Re-baseline `base_paragraphs` if a failed batch is discarded (`Ctrl+X`).
    pub fn revert_to_tab(&mut self, tab: &ParsedDocTab) {
        let fresh = extract_editable_paragraphs(tab);
        if !fresh.is_empty() {
            self.base_paragraphs = fresh.clone();
            self.paragraphs = fresh;
        }
        self.queued_table_ops.clear();
        self.dirty = false;
        self.dirty_op_count = 0;
        self.edit_version = self.edit_version.wrapping_add(1);
        self.last_edit_at = None;
        self.cursor_p = self.cursor_p.min(self.paragraphs.len().saturating_sub(1));
        self.clamp_cursor_col();
    }

    /// Materialize a live [`ParsedDocTab`] combining the base AST (keeping images, HRs, footnotes,
    /// table cell spans & backgrounds) with live edited paragraphs from `self.paragraphs`.
    /// Also returns a mapping `block_para_map` linking `(block_idx, cell_rc, para_in_cell)` to `editor_para_idx`.
    pub fn materialize_live_tab(
        &self,
        base_tab: &ParsedDocTab,
    ) -> (ParsedDocTab, HashMap<String, usize>) {
        materialize_tab_with_paragraphs(base_tab, &self.paragraphs)
    }

    /// Materialize a [`ParsedDocTab`] from committed post-save paragraphs and normalize their
    /// keys (`p:{b_idx}` / `t:{b_idx}:{r}:{c}:{cp_i}`) to match the new block indices.
    pub fn apply_committed_paragraphs_to_tab(
        base_tab: &ParsedDocTab,
        committed: &[EditableParagraph],
    ) -> (ParsedDocTab, Vec<EditableParagraph>) {
        let (new_tab, key_map) = materialize_tab_with_paragraphs(base_tab, committed);
        let mut normalized = committed.to_vec();
        for (ast_key, pi) in key_map {
            if let Some(ep) = normalized.get_mut(pi) {
                if let Some(b_str) = ast_key.strip_prefix("b:") {
                    ep.key = format!("p:{b_str}");
                    ep.table_cell = None;
                } else if let Some(rest) = ast_key.strip_prefix("t:") {
                    ep.key = format!("t:{rest}");
                    let parts: Vec<usize> = rest
                        .split(':')
                        .filter_map(|s| s.parse::<usize>().ok())
                        .collect();
                    if parts.len() == 4 {
                        let ts = ep.table_cell.map(|t| t.1).unwrap_or(0);
                        ep.table_cell = Some((parts[0], ts, parts[1], parts[2]));
                    }
                }
            }
        }
        (new_tab, normalized)
    }
}

pub fn materialize_tab_with_paragraphs(
    base_tab: &ParsedDocTab,
    paragraphs: &[EditableParagraph],
) -> (ParsedDocTab, HashMap<String, usize>) {
    // Group live paragraphs by their original key or table cell, plus newly inserted top-level paragraphs
    type TableCellMap<'a> = HashMap<(usize, usize, usize), Vec<(usize, &'a EditableParagraph)>>;
    let mut top_by_block: HashMap<usize, Vec<(usize, &EditableParagraph)>> = HashMap::new();
    let mut table_cells: TableCellMap<'_> = HashMap::new();
    let mut head_inserts: Vec<(usize, &EditableParagraph)> = Vec::new();
    let mut last_top_block: Option<usize> = None;

    for (pi, ep) in paragraphs.iter().enumerate() {
        if let Some((tb, _, r, c)) = ep.table_cell {
            table_cells.entry((tb, r, c)).or_default().push((pi, ep));
            last_top_block = Some(tb);
        } else if let Some(b_str) = ep.key.strip_prefix("p:") {
            if let Ok(b_idx) = b_str.parse::<usize>() {
                top_by_block.entry(b_idx).or_default().push((pi, ep));
                last_top_block = Some(b_idx);
            } else if let Some(prev_b) = last_top_block {
                top_by_block.entry(prev_b).or_default().push((pi, ep));
            } else {
                head_inserts.push((pi, ep));
            }
        } else if let Some(prev_b) = last_top_block {
            top_by_block.entry(prev_b).or_default().push((pi, ep));
        } else {
            head_inserts.push((pi, ep));
        }
    }

    let mut new_blocks: Vec<DocBlock> = Vec::with_capacity(base_tab.blocks.len() + 8);
    let mut key_to_editor_p: HashMap<String, usize> = HashMap::new();

    for (pi, ep) in head_inserts {
        let b_idx = new_blocks.len();
        key_to_editor_p.insert(format!("b:{b_idx}"), pi);
        new_blocks.push(DocBlock::Paragraph(ep.to_ast_paragraph(None)));
    }

    for (orig_b, block) in base_tab.blocks.iter().enumerate() {
        match block {
            DocBlock::Paragraph(orig_p) => {
                if let Some(list) = top_by_block.remove(&orig_b) {
                    for (idx_in_list, (pi, ep)) in list.into_iter().enumerate() {
                        let fb = if idx_in_list == 0 {
                            orig_p.bullet.as_ref()
                        } else {
                            None
                        };
                        let b_idx = new_blocks.len();
                        key_to_editor_p.insert(format!("b:{b_idx}"), pi);
                        new_blocks.push(DocBlock::Paragraph(ep.to_ast_paragraph(fb)));
                    }
                }
                // If absent from `top_by_block`, it was deleted locally -> omit!
            }
            DocBlock::Table {
                rows,
                col_count,
                stable_id,
                start_index,
                end_index,
            } => {
                let b_idx = new_blocks.len();
                // Derive live `(max_r, max_c)` strictly from remaining `table_cells` when this
                // table is present in `paragraphs` so locally deleted rows/cols disappear cleanly!
                let mut live_max_r = 0usize;
                let mut live_max_c = 0usize;
                for &(tb, r, c) in table_cells.keys() {
                    if tb == orig_b {
                        live_max_r = live_max_r.max(r + 1);
                        live_max_c = live_max_c.max(c + 1);
                    }
                }
                let max_r = if live_max_r > 0 {
                    live_max_r
                } else {
                    rows.len()
                };
                let max_c = if live_max_c > 0 {
                    live_max_c
                } else {
                    *col_count
                };
                let mut new_rows: Vec<Vec<TableCellAst>> = Vec::with_capacity(max_r);
                for r in 0..max_r {
                    let orig_row = rows.get(r);
                    let mut new_cells = Vec::with_capacity(max_c.max(1));
                    for c in 0..max_c {
                        if let Some(cell_paras) = table_cells.remove(&(orig_b, r, c)) {
                            let orig_cell = orig_row.and_then(|rw| rw.get(c));
                            let mut ast_paras = Vec::with_capacity(cell_paras.len());
                            for (cp_i, (pi, ep)) in cell_paras.into_iter().enumerate() {
                                let fb = orig_cell
                                    .and_then(|oc| oc.paragraphs.get(cp_i))
                                    .and_then(|op| op.bullet.as_ref());
                                key_to_editor_p.insert(format!("t:{b_idx}:{r}:{c}:{cp_i}"), pi);
                                ast_paras.push(ep.to_ast_paragraph(fb));
                            }
                            new_cells.push(TableCellAst {
                                paragraphs: ast_paras,
                                row_span: orig_cell.map(|oc| oc.row_span).unwrap_or(1),
                                col_span: orig_cell.map(|oc| oc.col_span).unwrap_or(1),
                                background: orig_cell.and_then(|oc| oc.background),
                                start_index: orig_cell.map(|oc| oc.start_index).unwrap_or(0),
                                end_index: orig_cell.map(|oc| oc.end_index).unwrap_or(0),
                            });
                        } else if live_max_r == 0 {
                            if let Some(orig_cell) = orig_row.and_then(|rw| rw.get(c)) {
                                new_cells.push(orig_cell.clone());
                            }
                        } else {
                            // Covered placeholder cell inside a live table row
                            new_cells.push(TableCellAst {
                                paragraphs: Vec::new(),
                                row_span: 1,
                                col_span: 1,
                                background: None,
                                start_index: 0,
                                end_index: 0,
                            });
                        }
                    }
                    if !new_cells.is_empty() {
                        new_rows.push(new_cells);
                    }
                }
                let orig_first_p_start = rows
                    .first()
                    .and_then(|rw| rw.first())
                    .and_then(|cell| cell.paragraphs.first())
                    .map(|p| p.start_index);
                let new_first_p_start = new_rows
                    .first()
                    .and_then(|rw| rw.first())
                    .and_then(|cell| cell.paragraphs.first())
                    .map(|p| p.start_index);
                let table_start_delta = match (orig_first_p_start, new_first_p_start) {
                    (Some(o), Some(n)) if o > 0 && n > 0 => n - o,
                    _ => 0,
                };
                let new_table_start = (*start_index + table_start_delta).max(0);
                let new_table_end = new_rows
                    .last()
                    .and_then(|rw| rw.last())
                    .and_then(|cell| cell.paragraphs.last())
                    .map(|p| p.end_index + 1)
                    .unwrap_or((*end_index + table_start_delta).max(new_table_start));
                new_blocks.push(DocBlock::Table {
                    rows: new_rows,
                    col_count: max_c,
                    stable_id: *stable_id,
                    start_index: new_table_start,
                    end_index: new_table_end,
                });
                // Any new top-level paragraphs inserted right after this table!
                if let Some(after_list) = top_by_block.remove(&orig_b) {
                    for (pi, ep) in after_list {
                        let nb_idx = new_blocks.len();
                        key_to_editor_p.insert(format!("b:{nb_idx}"), pi);
                        new_blocks.push(DocBlock::Paragraph(ep.to_ast_paragraph(None)));
                    }
                }
            }
            other => {
                new_blocks.push(other.clone());
            }
        }
    }

    // Flush any remaining top-level insertions
    let mut rem_keys: Vec<usize> = top_by_block.keys().copied().collect();
    rem_keys.sort_unstable();
    for k in rem_keys {
        if let Some(list) = top_by_block.remove(&k) {
            for (pi, ep) in list {
                let b_idx = new_blocks.len();
                key_to_editor_p.insert(format!("b:{b_idx}"), pi);
                new_blocks.push(DocBlock::Paragraph(ep.to_ast_paragraph(None)));
            }
        }
    }

    let live_tab = ParsedDocTab {
        tab_id: base_tab.tab_id.clone(),
        title: base_tab.title.clone(),
        nesting_level: base_tab.nesting_level,
        blocks: new_blocks,
        outline: base_tab.outline.clone(),
        images: base_tab.images.clone(),
        links: base_tab.links.clone(),
        footnotes: base_tab.footnotes.clone(),
    };
    (live_tab, key_to_editor_p)
}

impl DocEditorState {
    /// Apply hyperlink modal result (`text` + normalized `url`; empty `url` removes link).
    pub fn apply_hyperlink_result(
        &mut self,
        start_p: usize,
        start_c: usize,
        end_p: usize,
        end_c: usize,
        new_text: &str,
        url: &str,
    ) {
        let p_idx = start_p.min(self.paragraphs.len().saturating_sub(1));
        self.push_undo();
        let url_opt = normalize_link_url(url);

        if start_p == end_p {
            let p = &mut self.paragraphs[p_idx];
            let s = start_c.min(p.char_len());
            let e = end_c.min(p.char_len()).max(s);
            let old_text: String = p.text.chars().skip(s).take(e - s).collect();
            let replacement = if new_text.is_empty() {
                old_text.clone()
            } else {
                new_text.to_string()
            };
            let rep_len = replacement.chars().count();
            if replacement != old_text {
                replace_char_range_preserving_spans(p, s, e, &replacement);
            }
            let mut styles = p.char_styles();
            let final_e = (s + rep_len).min(styles.len());
            for st in &mut styles[s..final_e] {
                st.link_url = url_opt.clone();
            }
            p.set_char_styles(&styles);
            self.cursor_p = p_idx;
            self.cursor_c = final_e.min(p.char_len());
            self.desired_col = self.cursor_c;
        } else {
            // Multi-paragraph visual link apply/clear
            let lo = start_p.min(end_p);
            let hi = start_p
                .max(end_p)
                .min(self.paragraphs.len().saturating_sub(1));
            for (pi, p) in self.paragraphs.iter_mut().enumerate().take(hi + 1).skip(lo) {
                let mut styles = p.char_styles();
                let s = if pi == lo {
                    start_c.min(styles.len())
                } else {
                    0
                };
                let e = if pi == hi {
                    end_c.min(styles.len())
                } else {
                    styles.len()
                };
                for st in &mut styles[s..e] {
                    st.link_url = url_opt.clone();
                }
                p.set_char_styles(&styles);
            }
        }
        if self.is_visual_mode() {
            self.mode = DocEditorMode::Normal;
            self.clamp_cursor_col();
        }
        self.mark_dirty();
    }

    /// Execute a table structural mutation from the contextual `t` menu, updating in-memory
    /// editable paragraphs immediately AND queuing the Docs API `TableStructuralOp`!
    pub fn apply_table_op(&mut self, op: TableStructuralOp, table_block_idx: Option<usize>) {
        self.push_undo();
        match &op {
            TableStructuralOp::InsertRowBelow { row_index, .. }
            | TableStructuralOp::InsertRowAbove { row_index, .. } => {
                if let Some(tb) = table_block_idx {
                    let insert_at_row = if matches!(op, TableStructuralOp::InsertRowBelow { .. }) {
                        row_index + 1
                    } else {
                        *row_index
                    };
                    let mut max_col = 0usize;
                    let mut table_start = 1i64;
                    for p in &mut self.paragraphs {
                        if let Some((b, ts, r, c)) = p.table_cell {
                            if b == tb {
                                table_start = ts;
                                max_col = max_col.max(c + 1);
                                if r >= insert_at_row {
                                    p.table_cell = Some((b, ts, r + 1, c));
                                }
                            }
                        }
                    }
                    let cols = max_col.max(1);
                    // Insert empty cell paragraphs at the right spot
                    let insert_pos = self
                        .paragraphs
                        .iter()
                        .position(|p| {
                            p.table_cell
                                .is_some_and(|(b, _, r, _)| b == tb && r >= insert_at_row)
                        })
                        .or_else(|| {
                            self.paragraphs
                                .iter()
                                .rposition(|p| p.table_cell.is_some_and(|(b, _, _, _)| b == tb))
                                .map(|i| i + 1)
                        })
                        .unwrap_or(self.cursor_p + 1);
                    for c in 0..cols {
                        let key = format!("new:tcell:{}", self.next_new_id);
                        self.next_new_id += 1;
                        self.paragraphs.insert(
                            insert_pos + c,
                            EditableParagraph::new_empty(
                                key,
                                Some((tb, table_start, insert_at_row, c)),
                            ),
                        );
                    }
                    self.cursor_p = insert_pos.min(self.paragraphs.len().saturating_sub(1));
                    self.cursor_c = 0;
                }
            }
            TableStructuralOp::DeleteRow { row_index, .. } => {
                if let Some(tb) = table_block_idx {
                    let row_count = self
                        .paragraphs
                        .iter()
                        .filter_map(|p| p.table_cell.filter(|(b, _, _, _)| *b == tb).map(|x| x.2))
                        .collect::<HashSet<_>>()
                        .len();
                    if row_count > 1 {
                        self.paragraphs.retain(|p| {
                            !p.table_cell
                                .is_some_and(|(b, _, r, _)| b == tb && r == *row_index)
                        });
                        for p in &mut self.paragraphs {
                            if let Some((b, ts, r, c)) = p.table_cell {
                                if b == tb && r > *row_index {
                                    p.table_cell = Some((b, ts, r - 1, c));
                                }
                            }
                        }
                        self.cursor_p = self.cursor_p.min(self.paragraphs.len().saturating_sub(1));
                        self.clamp_cursor_col();
                    }
                }
            }
            TableStructuralOp::InsertColRight { col_index, .. }
            | TableStructuralOp::InsertColLeft { col_index, .. } => {
                if let Some(tb) = table_block_idx {
                    self.locked_table_col_widths.clear();
                    let insert_at_col = if matches!(op, TableStructuralOp::InsertColRight { .. }) {
                        col_index + 1
                    } else {
                        *col_index
                    };
                    let mut rows_seen = HashSet::new();
                    let mut table_start = 1i64;
                    for p in &mut self.paragraphs {
                        if let Some((b, ts, r, c)) = p.table_cell {
                            if b == tb {
                                table_start = ts;
                                rows_seen.insert(r);
                                if c >= insert_at_col {
                                    p.table_cell = Some((b, ts, r, c + 1));
                                }
                            }
                        }
                    }
                    let mut sorted_rows: Vec<usize> = rows_seen.into_iter().collect();
                    sorted_rows.sort_unstable();
                    for r in sorted_rows {
                        let pos = self
                            .paragraphs
                            .iter()
                            .position(|p| {
                                p.table_cell.is_some_and(|(b, _, rr, cc)| {
                                    b == tb && rr == r && cc >= insert_at_col
                                })
                            })
                            .or_else(|| {
                                self.paragraphs
                                    .iter()
                                    .rposition(|p| {
                                        p.table_cell.is_some_and(|(b, _, rr, _)| b == tb && rr == r)
                                    })
                                    .map(|i| i + 1)
                            })
                            .unwrap_or(self.paragraphs.len());
                        let key = format!("new:tcell:{}", self.next_new_id);
                        self.next_new_id += 1;
                        self.paragraphs.insert(
                            pos,
                            EditableParagraph::new_empty(
                                key,
                                Some((tb, table_start, r, insert_at_col)),
                            ),
                        );
                    }
                }
            }
            TableStructuralOp::DeleteCol { col_index, .. } => {
                if let Some(tb) = table_block_idx {
                    self.locked_table_col_widths.clear();
                    let col_count = self
                        .paragraphs
                        .iter()
                        .filter_map(|p| p.table_cell.filter(|(b, _, _, _)| *b == tb).map(|x| x.3))
                        .collect::<HashSet<_>>()
                        .len();
                    if col_count > 1 {
                        self.paragraphs.retain(|p| {
                            !p.table_cell
                                .is_some_and(|(b, _, _, c)| b == tb && c == *col_index)
                        });
                        for p in &mut self.paragraphs {
                            if let Some((b, ts, r, c)) = p.table_cell {
                                if b == tb && c > *col_index {
                                    p.table_cell = Some((b, ts, r, c - 1));
                                }
                            }
                        }
                        self.cursor_p = self.cursor_p.min(self.paragraphs.len().saturating_sub(1));
                        self.clamp_cursor_col();
                    }
                }
            }
            TableStructuralOp::MergeCells { .. }
            | TableStructuralOp::UnmergeCells { .. }
            | TableStructuralOp::InsertTable { .. } => {
                // Server flush + quiet sync rebuilds exact merged cell geometry immediately
            }
        }
        self.queued_table_ops.push(op);
        self.mark_dirty();
    }

    /// Handle bracketed paste (`Event::Paste`) cleanly in Insert or Normal mode.
    pub fn handle_paste(&mut self, raw: &str) -> DocEditorAction {
        let cleaned = raw.replace("\r\n", "\n").replace('\r', "\n");
        if cleaned.is_empty() {
            return DocEditorAction::None;
        }
        self.armed_atomic_delete = None;
        self.push_undo();
        self.in_insert_burst = false;

        let parts: Vec<&str> = cleaned.split('\n').collect();
        if parts.len() == 1 || self.paragraphs[self.cursor_p].table_cell.is_some() {
            let flat = if self.paragraphs[self.cursor_p].table_cell.is_some() {
                cleaned.replace('\n', " ")
            } else {
                parts[0].to_string()
            };
            let at = if self.mode == DocEditorMode::Insert {
                self.cursor_c
            } else {
                (self.cursor_c + 1).min(self.cur_len())
            };
            self.insert_styled_str_at_cursor_pos(self.cursor_p, at, &flat);
            self.cursor_c = at + flat.chars().count();
            if self.mode != DocEditorMode::Insert {
                self.cursor_c = self.cursor_c.saturating_sub(1);
            }
        } else {
            // Multi-line paste: split current paragraph and insert middle lines cleanly
            let at = if self.mode == DocEditorMode::Insert {
                self.cursor_c
            } else {
                (self.cursor_c + 1).min(self.cur_len())
            };
            let right_tail = self.split_paragraph_content(self.cursor_p, at);
            self.insert_styled_str_at_cursor_pos(self.cursor_p, at, parts[0]);
            for (idx, line) in parts.iter().enumerate().skip(1) {
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                let mut np = EditableParagraph::new_empty(new_key, None);
                np.text = (*line).to_string();
                if idx == parts.len() - 1 {
                    let end_c = np.char_len();
                    append_paragraph_tail(&mut np, right_tail.clone());
                    self.paragraphs.insert(self.cursor_p + idx, np);
                    self.cursor_p += idx;
                    self.cursor_c = end_c;
                } else {
                    self.paragraphs.insert(self.cursor_p + idx, np);
                }
            }
        }
        self.desired_col = self.cursor_c;
        self.mark_dirty();
        DocEditorAction::None
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DocEditorAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // Global editor keys across all sub-modes
        if dash_ui::terminal::is_submit_key(key) {
            return DocEditorAction::RequestSaveNow;
        }
        if ctrl {
            match key.code {
                KeyCode::Char('q') => return DocEditorAction::RequestDiscardAndExit,
                KeyCode::Char('x') => return DocEditorAction::RequestDiscardFailed,
                _ => {}
            }
        }

        // Scoped Inline Formatting: ONLY in Insert and Visual modes (`Ctrl+B` stays PageUp in Normal!)
        if self.mode == DocEditorMode::Insert || self.is_visual_mode() {
            if ctrl {
                match key.code {
                    KeyCode::Char('b') => return self.handle_format_shortcut("bold"),
                    KeyCode::Char('i') => return self.handle_format_shortcut("italic"),
                    KeyCode::Char('`') => return self.handle_format_shortcut("code"),
                    KeyCode::Char('k') => return self.prepare_link_modal_action(),
                    _ => {}
                }
            }
            if alt && key.code == KeyCode::Char('`') {
                return self.handle_format_shortcut("code");
            }
        }

        // Clear armed atomic delete if this key is NOT Backspace/Delete/Ctrl+H/x/X
        let is_ctrl_h_bs =
            self.mode == DocEditorMode::Insert && ctrl && key.code == KeyCode::Char('h');
        if !is_ctrl_h_bs
            && !matches!(
                key.code,
                KeyCode::Backspace | KeyCode::Delete | KeyCode::Char('x') | KeyCode::Char('X')
            )
        {
            self.armed_atomic_delete = None;
        }

        match self.mode {
            DocEditorMode::Insert => self.handle_insert_key(key),
            DocEditorMode::Normal => self.handle_normal_key(key),
            DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                self.handle_visual_key(key)
            }
        }
    }

    fn handle_format_shortcut(&mut self, kind: &str) -> DocEditorAction {
        if self.mode == DocEditorMode::Insert {
            // Toggle ActiveTypingStyle WITHOUT kicking back to Normal mode!
            match kind {
                "bold" => self.active_style.bold = !self.active_style.bold,
                "italic" => self.active_style.italic = !self.active_style.italic,
                "code" => self.active_style.code = !self.active_style.code,
                _ => {}
            }
            let state_str = match kind {
                "bold" => {
                    if self.active_style.bold {
                        "Bold ON"
                    } else {
                        "Bold OFF"
                    }
                }
                "italic" => {
                    if self.active_style.italic {
                        "Italic ON"
                    } else {
                        "Italic OFF"
                    }
                }
                _ => {
                    if self.active_style.code {
                        "Inline Code ON"
                    } else {
                        "Inline Code OFF"
                    }
                }
            };
            return DocEditorAction::Toast(state_str.into());
        }

        // Visual mode: toggle format across exact Visual selection (single or multi-paragraph!)
        if let Some(((sp, sc), (ep, ec))) = self.visual_bounds() {
            self.push_undo();
            // Determine whether EVERY non-empty char in selection already has this style
            let mut all_set = true;
            let mut any_char = false;
            for (pi, p) in self.paragraphs.iter().enumerate().take(ep + 1).skip(sp) {
                let styles = p.char_styles();
                let s = if pi == sp { sc.min(styles.len()) } else { 0 };
                let e = if pi == ep {
                    ec.min(styles.len())
                } else {
                    styles.len()
                };
                for st in &styles[s..e] {
                    any_char = true;
                    let has = match kind {
                        "bold" => st.bold,
                        "italic" => st.italic,
                        "code" => st.code,
                        _ => false,
                    };
                    if !has {
                        all_set = false;
                    }
                }
            }
            if any_char {
                let target_val = !all_set;
                for (pi, p) in self.paragraphs.iter_mut().enumerate().take(ep + 1).skip(sp) {
                    let mut styles = p.char_styles();
                    let s = if pi == sp { sc.min(styles.len()) } else { 0 };
                    let e = if pi == ep {
                        ec.min(styles.len())
                    } else {
                        styles.len()
                    };
                    for st in &mut styles[s..e] {
                        match kind {
                            "bold" => st.bold = target_val,
                            "italic" => st.italic = target_val,
                            "code" => st.code = target_val,
                            _ => {}
                        }
                    }
                    p.set_char_styles(&styles);
                }
                self.mark_dirty();
            }
            self.mode = DocEditorMode::Normal;
            self.clamp_cursor_col();
            return DocEditorAction::Toast(format!(
                "{} {}",
                match kind {
                    "bold" => "Bold",
                    "italic" => "Italic",
                    _ => "Inline Code",
                },
                if !all_set { "applied" } else { "removed" }
            ));
        }
        DocEditorAction::None
    }

    fn prepare_link_modal_action(&self) -> DocEditorAction {
        if let Some(((sp, sc), (ep, ec))) = self.visual_bounds() {
            let text = if sp == ep {
                self.paragraphs[sp]
                    .text
                    .chars()
                    .skip(sc)
                    .take(ec.saturating_sub(sc))
                    .collect()
            } else {
                String::new()
            };
            let existing_url = self.paragraphs[sp]
                .style_at(sc)
                .link_url
                .unwrap_or_default();
            return DocEditorAction::OpenLinkModal {
                initial_text: text,
                initial_url: existing_url,
                start_p: sp,
                start_c: sc,
                end_p: ep,
                end_c: ec,
            };
        }

        // Insert mode: check existing link under/adjacent to cursor, else word under cursor, else empty at cursor
        let p = &self.paragraphs[self.cursor_p];
        let probe = self.cursor_c.min(p.char_len().saturating_sub(1));
        if let Some(fmt) = p
            .formats
            .iter()
            .find(|f| f.link_url.is_some() && probe >= f.start_char && probe < f.end_char)
        {
            let text: String = p
                .text
                .chars()
                .skip(fmt.start_char)
                .take(fmt.end_char - fmt.start_char)
                .collect();
            return DocEditorAction::OpenLinkModal {
                initial_text: text,
                initial_url: fmt.link_url.clone().unwrap_or_default(),
                start_p: self.cursor_p,
                start_c: fmt.start_char,
                end_p: self.cursor_p,
                end_c: fmt.end_char,
            };
        }
        if let Some((s, e)) = resolve_text_object(&p.text, probe, 'w', true) {
            let text: String = p.text.chars().skip(s).take(e - s).collect();
            return DocEditorAction::OpenLinkModal {
                initial_text: text,
                initial_url: String::new(),
                start_p: self.cursor_p,
                start_c: s,
                end_p: self.cursor_p,
                end_c: e,
            };
        }
        DocEditorAction::OpenLinkModal {
            initial_text: String::new(),
            initial_url: String::new(),
            start_p: self.cursor_p,
            start_c: self.cursor_c,
            end_p: self.cursor_p,
            end_c: self.cursor_c,
        }
    }

    // -----------------------------------------------------------------------
    // Insert Mode
    // -----------------------------------------------------------------------

    fn enter_insert_mode(&mut self) {
        self.push_undo();
        self.mode = DocEditorMode::Insert;
        self.in_insert_burst = true;
        self.last_insert_at = Some(Instant::now());
        self.count_prefix = None;
        self.op_count = None;
        self.pending = None;
    }

    fn maybe_checkpoint_insert_burst(&mut self) {
        let stale = self
            .last_insert_at
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(1500));
        if !self.in_insert_burst || stale {
            self.push_undo();
            self.in_insert_burst = true;
        }
        self.last_insert_at = Some(Instant::now());
    }

    fn handle_insert_key(&mut self, key: KeyEvent) -> DocEditorAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // Emacs / readline Insert shortcuts
        if ctrl {
            match key.code {
                KeyCode::Char('h') => return self.insert_backspace(),
                KeyCode::Char('w') => {
                    self.push_undo();
                    self.in_insert_burst = false;
                    let target =
                        prev_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                    if target < self.cursor_c {
                        let p = &mut self.paragraphs[self.cursor_p];
                        remove_char_range_preserving_spans(p, target, self.cursor_c);
                        self.cursor_c = target;
                        self.desired_col = self.cursor_c;
                        self.mark_dirty();
                    }
                    return DocEditorAction::None;
                }
                KeyCode::Char('u') => {
                    if self.cursor_c > 0 {
                        self.push_undo();
                        self.in_insert_burst = false;
                        let p = &mut self.paragraphs[self.cursor_p];
                        remove_char_range_preserving_spans(p, 0, self.cursor_c);
                        self.cursor_c = 0;
                        self.desired_col = 0;
                        self.mark_dirty();
                    }
                    return DocEditorAction::None;
                }
                KeyCode::Char('a') => {
                    self.cursor_c = 0;
                    self.desired_col = 0;
                    return DocEditorAction::None;
                }
                KeyCode::Char('e') => {
                    self.cursor_c = self.cur_len();
                    self.desired_col = self.cursor_c;
                    return DocEditorAction::None;
                }
                KeyCode::Left => {
                    self.cursor_c =
                        prev_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                    self.desired_col = self.cursor_c;
                    return DocEditorAction::None;
                }
                KeyCode::Right => {
                    self.cursor_c =
                        next_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                    self.desired_col = self.cursor_c;
                    return DocEditorAction::None;
                }
                _ => {}
            }
        }

        if alt {
            match key.code {
                KeyCode::Char('b') | KeyCode::Left => {
                    self.cursor_c =
                        prev_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                    self.desired_col = self.cursor_c;
                    return DocEditorAction::None;
                }
                KeyCode::Char('f') | KeyCode::Right => {
                    self.cursor_c =
                        next_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                    self.desired_col = self.cursor_c;
                    return DocEditorAction::None;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Esc => {
                self.mode = DocEditorMode::Normal;
                self.in_insert_burst = false;
                self.active_style.clear();
                self.armed_atomic_delete = None;
                self.cursor_c = self.cursor_c.saturating_sub(1);
                self.clamp_cursor_col();
                self.desired_col = self.cursor_c;
            }
            KeyCode::Backspace => return self.insert_backspace(),
            KeyCode::Delete => return self.insert_delete_forward(),
            KeyCode::Tab => {
                if self.paragraphs[self.cursor_p].table_cell.is_some() {
                    // Jump to next table cell!
                    self.jump_table_cell(true);
                } else if self.paragraphs[self.cursor_p].bullet_ordered.is_some() {
                    self.push_undo();
                    self.in_insert_burst = false;
                    let p = &mut self.paragraphs[self.cursor_p];
                    p.bullet_nesting = (p.bullet_nesting + 1).min(8);
                    self.mark_dirty();
                } else {
                    self.maybe_checkpoint_insert_burst();
                    self.insert_styled_str_at_cursor_pos(self.cursor_p, self.cursor_c, "    ");
                    self.cursor_c += 4;
                    self.desired_col = self.cursor_c;
                    self.mark_dirty();
                }
            }
            KeyCode::BackTab => {
                if self.paragraphs[self.cursor_p].table_cell.is_some() {
                    self.jump_table_cell(false);
                } else if self.paragraphs[self.cursor_p].bullet_ordered.is_some() {
                    self.push_undo();
                    self.in_insert_burst = false;
                    let p = &mut self.paragraphs[self.cursor_p];
                    if p.bullet_nesting > 0 {
                        p.bullet_nesting -= 1;
                    } else {
                        p.bullet_ordered = None;
                    }
                    self.mark_dirty();
                }
            }
            KeyCode::Enter => {
                self.push_undo();
                self.in_insert_burst = false;
                let p_cur = &self.paragraphs[self.cursor_p];
                // Enter on empty bullet exits list cleanly!
                if p_cur.bullet_ordered.is_some() && p_cur.text.trim().is_empty() {
                    let p = &mut self.paragraphs[self.cursor_p];
                    if p.bullet_nesting > 0 {
                        p.bullet_nesting -= 1;
                    } else {
                        p.bullet_ordered = None;
                    }
                    self.mark_dirty();
                    return DocEditorAction::None;
                }
                let at_eol = self.cursor_c >= p_cur.char_len();
                let was_heading = p_cur.heading_level.is_some();
                let inherit_bullet = p_cur.bullet_ordered;
                let inherit_nesting = p_cur.bullet_nesting;
                let table_cell = p_cur.table_cell;
                let tail = self.split_paragraph_content(self.cursor_p, self.cursor_c);
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                let mut new_para = EditableParagraph::new_empty(new_key, table_cell);
                // Heading at EOL creates NORMAL_TEXT; mid-heading split also continues as NORMAL_TEXT
                let _ = (was_heading, at_eol);
                new_para.heading_level = None;
                new_para.bullet_ordered = inherit_bullet;
                new_para.bullet_nesting = inherit_nesting;
                append_paragraph_tail(&mut new_para, tail);
                self.paragraphs.insert(self.cursor_p + 1, new_para);
                self.cursor_p += 1;
                self.cursor_c = 0;
                self.desired_col = 0;
                self.mark_dirty();
            }
            KeyCode::Left => {
                self.cursor_c = self.cursor_c.saturating_sub(1);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Right => {
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len());
                self.desired_col = self.cursor_c;
            }
            KeyCode::Up => {
                self.cursor_p = self.cursor_p.saturating_sub(1);
                self.cursor_c = self.desired_col.min(self.cur_len());
            }
            KeyCode::Down => {
                self.cursor_p = (self.cursor_p + 1).min(self.paragraphs.len().saturating_sub(1));
                self.cursor_c = self.desired_col.min(self.cur_len());
            }
            KeyCode::Home => {
                self.cursor_c = 0;
                self.desired_col = 0;
            }
            KeyCode::End => {
                self.cursor_c = self.cur_len();
                self.desired_col = self.cursor_c;
            }
            KeyCode::PageUp => {
                let step = ((self.view_height * 4) / 5).max(1);
                self.cursor_p = self.cursor_p.saturating_sub(step);
                self.cursor_c = self.desired_col.min(self.cur_len());
            }
            KeyCode::PageDown => {
                let step = ((self.view_height * 4) / 5).max(1);
                self.cursor_p = (self.cursor_p + step).min(self.paragraphs.len().saturating_sub(1));
                self.cursor_c = self.desired_col.min(self.cur_len());
            }
            KeyCode::Char(ch) if !ctrl && !alt => {
                self.maybe_checkpoint_insert_burst();
                self.insert_styled_char_at_cursor(ch);
                if ch == ' ' {
                    self.try_block_markdown_auto_trigger();
                } else if matches!(ch, '*' | '`' | '~' | ')') {
                    self.try_inline_markdown_auto_trigger(ch);
                }
                self.desired_col = self.cursor_c;
                self.mark_dirty();
            }
            _ => {}
        }
        DocEditorAction::None
    }

    fn insert_backspace(&mut self) -> DocEditorAction {
        if self.cursor_c > 0 {
            let target_idx = self.cursor_c - 1;
            // 2-step Backspace safety for atomic SmartChip / FootnoteRef / InlineImage!
            if let Some(atom) = self.paragraphs[self.cursor_p].atomic_at(target_idx) {
                let kind_name = atom.kind.kind_name();
                if self.armed_atomic_delete != Some((self.cursor_p, target_idx)) {
                    self.armed_atomic_delete = Some((self.cursor_p, target_idx));
                    return DocEditorAction::Toast(format!(
                        "Backspace again to delete {kind_name}"
                    ));
                }
                self.armed_atomic_delete = None;
                self.push_undo();
                self.in_insert_burst = false;
            } else {
                self.maybe_checkpoint_insert_burst();
            }
            let p = &mut self.paragraphs[self.cursor_p];
            remove_char_range_preserving_spans(p, target_idx, target_idx + 1);
            self.cursor_c = target_idx;
            self.desired_col = self.cursor_c;
            self.mark_dirty();
            return DocEditorAction::None;
        }

        // At col 0: outdent/un-bullet/revert heading/quote/code_block, else merge with prev para
        self.push_undo();
        self.in_insert_burst = false;
        let p = &mut self.paragraphs[self.cursor_p];
        if p.bullet_ordered.is_some() {
            if p.bullet_nesting > 0 {
                p.bullet_nesting -= 1;
            } else {
                p.bullet_ordered = None;
            }
            self.mark_dirty();
            return DocEditorAction::None;
        }
        if p.text.is_empty() && (p.heading_level.is_some() || p.is_quote || p.is_code_block) {
            p.heading_level = None;
            p.is_quote = false;
            p.is_code_block = false;
            self.mark_dirty();
            return DocEditorAction::None;
        }
        if self.cursor_p > 0
            && self.paragraphs[self.cursor_p].table_cell.is_none()
            && self.paragraphs[self.cursor_p - 1].table_cell.is_none()
        {
            let removed = self.paragraphs.remove(self.cursor_p);
            self.cursor_p -= 1;
            let prev_len = self.paragraphs[self.cursor_p].char_len();
            append_paragraph_tail(&mut self.paragraphs[self.cursor_p], removed);
            self.cursor_c = prev_len;
            self.desired_col = self.cursor_c;
            self.mark_dirty();
        }
        DocEditorAction::None
    }

    fn insert_delete_forward(&mut self) -> DocEditorAction {
        let len = self.cur_len();
        if self.cursor_c < len {
            let target_idx = self.cursor_c;
            if let Some(atom) = self.paragraphs[self.cursor_p].atomic_at(target_idx) {
                let kind_name = atom.kind.kind_name();
                if self.armed_atomic_delete != Some((self.cursor_p, target_idx)) {
                    self.armed_atomic_delete = Some((self.cursor_p, target_idx));
                    return DocEditorAction::Toast(format!("Delete again to delete {kind_name}"));
                }
                self.armed_atomic_delete = None;
                self.push_undo();
                self.in_insert_burst = false;
            } else {
                self.maybe_checkpoint_insert_burst();
            }
            let p = &mut self.paragraphs[self.cursor_p];
            remove_char_range_preserving_spans(p, target_idx, target_idx + 1);
            self.mark_dirty();
        } else if self.cursor_p + 1 < self.paragraphs.len()
            && self.paragraphs[self.cursor_p].table_cell.is_none()
            && self.paragraphs[self.cursor_p + 1].table_cell.is_none()
        {
            self.push_undo();
            self.in_insert_burst = false;
            let next = self.paragraphs.remove(self.cursor_p + 1);
            append_paragraph_tail(&mut self.paragraphs[self.cursor_p], next);
            self.mark_dirty();
        }
        DocEditorAction::None
    }

    fn jump_table_cell(&mut self, forward: bool) {
        let Some((tb, _, _, _)) = self.paragraphs[self.cursor_p].table_cell else {
            return;
        };
        if forward {
            if let Some(next_i) = (self.cursor_p + 1..self.paragraphs.len()).find(|&i| {
                self.paragraphs[i]
                    .table_cell
                    .is_some_and(|(b, _, _, _)| b == tb)
            }) {
                self.cursor_p = next_i;
                self.cursor_c = self.cur_len();
                self.desired_col = self.cursor_c;
            }
        } else if let Some(prev_i) = (0..self.cursor_p).rev().find(|&i| {
            self.paragraphs[i]
                .table_cell
                .is_some_and(|(b, _, _, _)| b == tb)
        }) {
            self.cursor_p = prev_i;
            self.cursor_c = self.cur_len();
            self.desired_col = self.cursor_c;
        }
    }

    fn insert_styled_char_at_cursor(&mut self, ch: char) {
        let mut s = [0u8; 4];
        let text = ch.encode_utf8(&mut s);
        self.insert_styled_str_at_cursor_pos(self.cursor_p, self.cursor_c, text);
        self.cursor_c += 1;
    }

    fn insert_styled_str_at_cursor_pos(&mut self, p_idx: usize, at_char: usize, text: &str) {
        let delta = text.chars().count();
        if delta == 0 {
            return;
        }
        let active = self.active_style;
        let p = &mut self.paragraphs[p_idx];
        let mut styles = p.char_styles();
        // Zero link-bleed: newly typed text NEVER inherits an adjacent link unless explicitly inside!
        let ins_style = CharStyle {
            bold: active.bold,
            italic: active.italic,
            strikethrough: active.strikethrough,
            code: active.code,
            link_url: None,
        };
        insert_str_at(&mut p.text, at_char, text);
        p.shift_spans_on_insert(at_char, delta);
        styles.splice(at_char..at_char, std::iter::repeat_n(ins_style, delta));
        p.set_char_styles(&styles);
    }

    /// Block Markdown auto-triggers on Space at start of paragraph:
    /// `# `..`###### `, `- `, `* `, `1. `, `> `, ```` ``` ````.
    fn try_block_markdown_auto_trigger(&mut self) {
        let p = &mut self.paragraphs[self.cursor_p];
        if p.table_cell.is_some() {
            return;
        }
        let prefix: String = p.text.chars().take(self.cursor_c).collect();
        let matched = match prefix.as_str() {
            "# " => {
                p.heading_level = Some(1);
                true
            }
            "## " => {
                p.heading_level = Some(2);
                true
            }
            "### " => {
                p.heading_level = Some(3);
                true
            }
            "#### " => {
                p.heading_level = Some(4);
                true
            }
            "##### " => {
                p.heading_level = Some(5);
                true
            }
            "###### " => {
                p.heading_level = Some(6);
                true
            }
            "- " | "* " => {
                p.bullet_ordered = Some(false);
                true
            }
            "1. " => {
                p.bullet_ordered = Some(true);
                true
            }
            "> " => {
                p.is_quote = true;
                true
            }
            "``` " => {
                p.is_code_block = true;
                true
            }
            _ => false,
        };
        if matched {
            let p_len = prefix.chars().count();
            remove_char_range_preserving_spans(p, 0, p_len);
            self.cursor_c = 0;
        }
    }

    /// Insert-mode inline Markdown auto-triggers on closing `*`, `` ` ``, `~`, or `)`:
    /// `**bold**`, `*italic*`, `` `code` ``, `~~strike~~`, `[label](url)`.
    /// Pushes an undo checkpoint of the literal Markdown text FIRST so a single `u` reverts back
    /// to literal Markdown, and resets `active_style` to prevent style bleed!
    fn try_inline_markdown_auto_trigger(&mut self, trigger: char) {
        let before: Vec<char> = self.paragraphs[self.cursor_p]
            .text
            .chars()
            .take(self.cursor_c)
            .collect();
        let n = before.len();
        if n < 3 {
            return;
        }

        // Match pattern ending right at `n`
        enum MatchKind {
            Bold(usize, String),
            Italic(usize, String),
            Code(usize, String),
            Strike(usize, String),
            Link(usize, String, String),
        }

        let matched = match trigger {
            '*' => {
                if n >= 5 && before[n - 1] == '*' && before[n - 2] == '*' {
                    // Search backward for opening "**"
                    let mut open = None;
                    for i in (0..n - 2).rev() {
                        if i >= 1 && before[i] == '*' && before[i - 1] == '*' {
                            let inner: String = before[i + 1..n - 2].iter().collect();
                            if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ')
                            {
                                open = Some((i - 1, inner));
                            }
                            break;
                        }
                    }
                    open.map(|(s, inner)| MatchKind::Bold(s, inner))
                } else if n >= 3 && before[n - 1] == '*' && before[n - 2] != '*' {
                    // Search backward for single '*' (not preceded or followed by '*')
                    let mut open = None;
                    for i in (0..n - 1).rev() {
                        if before[i] == '*' {
                            let prev_star = i > 0 && before[i - 1] == '*';
                            let next_star = i + 1 < n - 1 && before[i + 1] == '*';
                            if !prev_star && !next_star {
                                let inner: String = before[i + 1..n - 1].iter().collect();
                                if !inner.is_empty()
                                    && !inner.starts_with(' ')
                                    && !inner.ends_with(' ')
                                {
                                    open = Some((i, inner));
                                }
                            }
                            break;
                        }
                    }
                    open.map(|(s, inner)| MatchKind::Italic(s, inner))
                } else {
                    None
                }
            }
            '`' => {
                let mut open = None;
                for i in (0..n - 1).rev() {
                    if before[i] == '`' {
                        let inner: String = before[i + 1..n - 1].iter().collect();
                        if !inner.is_empty() {
                            open = Some((i, inner));
                        }
                        break;
                    }
                }
                open.map(|(s, inner)| MatchKind::Code(s, inner))
            }
            '~' => {
                if n >= 5 && before[n - 1] == '~' && before[n - 2] == '~' {
                    let mut open = None;
                    for i in (0..n - 2).rev() {
                        if i >= 1 && before[i] == '~' && before[i - 1] == '~' {
                            let inner: String = before[i + 1..n - 2].iter().collect();
                            if !inner.is_empty() {
                                open = Some((i - 1, inner));
                            }
                            break;
                        }
                    }
                    open.map(|(s, inner)| MatchKind::Strike(s, inner))
                } else {
                    None
                }
            }
            ')' => {
                // Match `[label](url)` ending at `n`
                let s_str: String = before.iter().collect();
                if let Some(mid) = s_str.rfind("](") {
                    let url_raw = &s_str[mid + 2..s_str.len() - 1];
                    if !url_raw.is_empty() && !url_raw.contains(' ') {
                        if let Some(open_b) = s_str[..mid].rfind('[') {
                            let label = &s_str[open_b + 1..mid];
                            if !label.is_empty() {
                                let start_c = s_str[..open_b].chars().count();
                                Some(MatchKind::Link(
                                    start_c,
                                    label.to_string(),
                                    url_raw.to_string(),
                                ))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };

        let Some(m) = matched else {
            return;
        };

        // Push undo checkpoint of the LITERAL Markdown text BEFORE converting so one `u` reverts!
        self.push_undo();
        self.in_insert_burst = false;

        let p = &mut self.paragraphs[self.cursor_p];
        let (start_c, inner, style) = match m {
            MatchKind::Bold(s, t) => (
                s,
                t,
                CharStyle {
                    bold: true,
                    ..Default::default()
                },
            ),
            MatchKind::Italic(s, t) => (
                s,
                t,
                CharStyle {
                    italic: true,
                    ..Default::default()
                },
            ),
            MatchKind::Code(s, t) => (
                s,
                t,
                CharStyle {
                    code: true,
                    ..Default::default()
                },
            ),
            MatchKind::Strike(s, t) => (
                s,
                t,
                CharStyle {
                    strikethrough: true,
                    ..Default::default()
                },
            ),
            MatchKind::Link(s, label, url) => (
                s,
                label,
                CharStyle {
                    link_url: normalize_link_url(&url),
                    ..Default::default()
                },
            ),
        };

        let inner_len = inner.chars().count();
        replace_char_range_preserving_spans(p, start_c, n, &inner);
        let mut styles = p.char_styles();
        let style_end = (start_c + inner_len).min(styles.len());
        for st in &mut styles[start_c..style_end] {
            if style.bold {
                st.bold = true;
            }
            if style.italic {
                st.italic = true;
            }
            if style.strikethrough {
                st.strikethrough = true;
            }
            if style.code {
                st.code = true;
            }
            if style.link_url.is_some() {
                st.link_url = style.link_url.clone();
            }
        }
        p.set_char_styles(&styles);
        self.cursor_c = start_c + inner_len;
        // Reset active_style so subsequent typing does NOT bleed bold/italic/code/link!
        self.active_style.clear();
    }

    // -----------------------------------------------------------------------
    // Normal Mode
    // -----------------------------------------------------------------------

    fn effective_count(&mut self) -> usize {
        let a = self.count_prefix.take().unwrap_or(1);
        let b = self.op_count.take().unwrap_or(1);
        a.saturating_mul(b).clamp(1, 9999)
    }

    fn handle_normal_key(&mut self, key: KeyEvent) -> DocEditorAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // Esc in EDIT · NORMAL MUST stay in EDIT · NORMAL (cancel pending op/count/armed delete)!
        if key.code == KeyCode::Esc {
            self.pending = None;
            self.count_prefix = None;
            self.op_count = None;
            self.armed_atomic_delete = None;
            return DocEditorAction::None;
        }

        if let Some(pending) = self.pending.take() {
            return self.handle_pending_op(pending, key);
        }

        // Accumulate Vim count prefix (`1..9999`; `0` only continues an active count)
        if !ctrl {
            if let KeyCode::Char(d @ '0'..='9') = key.code {
                let digit = (d as u8 - b'0') as usize;
                if d != '0' || self.count_prefix.is_some() {
                    let next = self
                        .count_prefix
                        .unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(digit)
                        .min(9999);
                    self.count_prefix = Some(next.max(1));
                    return DocEditorAction::None;
                }
            }
        }

        // Viewport-scaled Ctrl paging & Ctrl+R redo
        if ctrl {
            let count = self.effective_count();
            match key.code {
                KeyCode::Char('r') => {
                    let mut did = false;
                    for _ in 0..count {
                        if self.redo() {
                            did = true;
                        }
                    }
                    if did {
                        return DocEditorAction::Toast("Redo".into());
                    }
                    return DocEditorAction::None;
                }
                KeyCode::Char('d') => {
                    let step = (self.view_height / 2).max(1) * count;
                    self.move_para_delta(step as isize);
                    return DocEditorAction::None;
                }
                KeyCode::Char('u') => {
                    let step = (self.view_height / 2).max(1) * count;
                    self.move_para_delta(-(step as isize));
                    return DocEditorAction::None;
                }
                KeyCode::Char('f') => {
                    let step = ((self.view_height * 4) / 5).max(1) * count;
                    self.move_para_delta(step as isize);
                    return DocEditorAction::None;
                }
                KeyCode::Char('b') => {
                    // MUST stay PageUp in EDIT · NORMAL!
                    let step = ((self.view_height * 4) / 5).max(1) * count;
                    self.move_para_delta(-(step as isize));
                    return DocEditorAction::None;
                }
                _ => return DocEditorAction::None,
            }
        }

        match key.code {
            KeyCode::Char('M') => {
                self.count_prefix = None;
                return DocEditorAction::ToggleExitToViewing;
            }
            // Passthrough reader search & comment navigation in EDIT · NORMAL!
            KeyCode::Char('/') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughSearch;
            }
            KeyCode::Char('n') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughSearchNext(true);
            }
            KeyCode::Char('N') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughSearchNext(false);
            }
            KeyCode::Char('*') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughWordSearch(true);
            }
            KeyCode::Char('#') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughWordSearch(false);
            }
            KeyCode::Char('J') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughCommentStep(true);
            }
            KeyCode::Char('K') => {
                self.count_prefix = None;
                return DocEditorAction::PassthroughCommentStep(false);
            }

            // Contextual `t` Table Menu / Insert Table (note: use `T` or pending `f/F/t/T`?
            // Wait: `t` in EDIT · NORMAL opens Table Menu / Insert Table when no count, OR wait:
            // Wave 3 asks for BOTH `f/F/t/T/;/,` AND `t` contextual Table Menu! Wait — let's check:
            // If `t` is pressed as a motion AFTER an operator (`dt.`, `ct)`, `yt,`), `handle_pending_op`
            // handles `t`/`T` as till-char! And in bare Normal mode, `t` opens the contextual Table
            // Menu / Insert Table while `T` finds till-char backward! That satisfies BOTH cleanly!)
            KeyCode::Char('t') => {
                self.count_prefix = None;
                if let Some((tb, ts, r, c)) = self.paragraphs[self.cursor_p].table_cell {
                    return DocEditorAction::OpenTableMenu {
                        table_block_idx: tb,
                        table_start_index: ts,
                        row: r,
                        col: c,
                    };
                }
                return DocEditorAction::OpenInsertTableModal;
            }
            KeyCode::Char('f') => {
                self.pending = Some(PendingOp::FindChar {
                    forward: true,
                    till: false,
                });
            }
            KeyCode::Char('F') => {
                self.pending = Some(PendingOp::FindChar {
                    forward: false,
                    till: false,
                });
            }
            KeyCode::Char('T') => {
                self.pending = Some(PendingOp::FindChar {
                    forward: false,
                    till: true,
                });
            }
            KeyCode::Char(';') => {
                let count = self.effective_count();
                if let Some((fwd, till, ch)) = self.last_find {
                    for _ in 0..count {
                        self.apply_find_char(fwd, till, ch);
                    }
                }
            }
            KeyCode::Char(',') => {
                let count = self.effective_count();
                if let Some((fwd, till, ch)) = self.last_find {
                    for _ in 0..count {
                        self.apply_find_char(!fwd, till, ch);
                    }
                }
            }

            // Enter Insert mode variants
            KeyCode::Char('i') => {
                self.count_prefix = None;
                self.enter_insert_mode();
            }
            KeyCode::Char('I') => {
                self.count_prefix = None;
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
                self.enter_insert_mode();
            }
            KeyCode::Char('a') => {
                self.count_prefix = None;
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len());
                self.desired_col = self.cursor_c;
                self.enter_insert_mode();
            }
            KeyCode::Char('A') => {
                self.count_prefix = None;
                self.cursor_c = self.cur_len();
                self.desired_col = self.cursor_c;
                self.enter_insert_mode();
            }
            KeyCode::Char('o') => {
                self.count_prefix = None;
                self.push_undo();
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                let mut np = EditableParagraph::new_empty(
                    new_key,
                    self.paragraphs[self.cursor_p].table_cell,
                );
                np.bullet_ordered = self.paragraphs[self.cursor_p].bullet_ordered;
                np.bullet_nesting = self.paragraphs[self.cursor_p].bullet_nesting;
                self.paragraphs.insert(self.cursor_p + 1, np);
                self.cursor_p += 1;
                self.cursor_c = 0;
                self.desired_col = 0;
                self.mode = DocEditorMode::Insert;
                self.in_insert_burst = true;
                self.mark_dirty();
            }
            KeyCode::Char('O') => {
                self.count_prefix = None;
                self.push_undo();
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                let mut np = EditableParagraph::new_empty(
                    new_key,
                    self.paragraphs[self.cursor_p].table_cell,
                );
                np.bullet_ordered = self.paragraphs[self.cursor_p].bullet_ordered;
                np.bullet_nesting = self.paragraphs[self.cursor_p].bullet_nesting;
                self.paragraphs.insert(self.cursor_p, np);
                self.cursor_c = 0;
                self.desired_col = 0;
                self.mode = DocEditorMode::Insert;
                self.in_insert_burst = true;
                self.mark_dirty();
            }

            // Motions with counts
            KeyCode::Char('h') | KeyCode::Left => {
                let n = self.effective_count();
                self.cursor_c = self.cursor_c.saturating_sub(n);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                let n = self.effective_count();
                self.cursor_c = (self.cursor_c + n).min(self.cur_len().saturating_sub(1));
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                let n = self.effective_count();
                self.move_para_delta(n as isize);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let n = self.effective_count();
                self.move_para_delta(-(n as isize));
            }
            KeyCode::PageUp => {
                let n = self.effective_count();
                let step = ((self.view_height * 4) / 5).max(1) * n;
                self.move_para_delta(-(step as isize));
            }
            KeyCode::PageDown => {
                let n = self.effective_count();
                let step = ((self.view_height * 4) / 5).max(1) * n;
                self.move_para_delta(step as isize);
            }
            KeyCode::Char('0') | KeyCode::Home => {
                self.count_prefix = None;
                self.cursor_c = 0;
                self.desired_col = 0;
            }
            KeyCode::Char('^') => {
                self.count_prefix = None;
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('_') => {
                let n = self.effective_count();
                if n > 1 {
                    self.move_para_delta((n - 1) as isize);
                }
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('$') | KeyCode::End => {
                let n = self.effective_count();
                if n > 1 {
                    self.move_para_delta((n - 1) as isize);
                }
                self.cursor_c = self.cur_len().saturating_sub(1);
                self.desired_col = usize::MAX / 2; // Sticky EOL curswant!
            }
            KeyCode::Char('|') => {
                let col = self.effective_count().saturating_sub(1);
                self.cursor_c = col.min(self.cur_len().saturating_sub(1));
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('-') => {
                let n = self.effective_count();
                self.move_para_delta(-(n as isize));
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('+') | KeyCode::Enter => {
                let n = self.effective_count();
                self.move_para_delta(n as isize);
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('w') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_word_forward(false);
                }
            }
            KeyCode::Char('W') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_word_forward(true);
                }
            }
            KeyCode::Char('b') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_word_backward(false);
                }
            }
            KeyCode::Char('B') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_word_backward(true);
                }
            }
            KeyCode::Char('e') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_word_end(false);
                }
            }
            KeyCode::Char('E') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_word_end(true);
                }
            }
            KeyCode::Char('{') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_blank_paragraph(false);
                }
            }
            KeyCode::Char('}') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_blank_paragraph(true);
                }
            }
            KeyCode::Char('(') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_sentence(false);
                }
            }
            KeyCode::Char(')') => {
                let n = self.effective_count();
                for _ in 0..n {
                    self.move_sentence(true);
                }
            }
            KeyCode::Char('%') => {
                self.count_prefix = None;
                self.move_matching_bracket();
            }
            KeyCode::Char('G') => {
                if let Some(line_num) = self.count_prefix.take() {
                    self.cursor_p = line_num
                        .saturating_sub(1)
                        .min(self.paragraphs.len().saturating_sub(1));
                } else {
                    self.cursor_p = self.paragraphs.len().saturating_sub(1);
                }
                self.clamp_cursor_col();
            }
            KeyCode::Char('g') => {
                self.pending = Some(PendingOp::Goto);
            }

            // Operators
            KeyCode::Char('d') => self.pending = Some(PendingOp::Delete),
            KeyCode::Char('c') => self.pending = Some(PendingOp::Change),
            KeyCode::Char('y') => self.pending = Some(PendingOp::Yank),
            KeyCode::Char('>') => self.pending = Some(PendingOp::Indent),
            KeyCode::Char('<') => self.pending = Some(PendingOp::Outdent),
            KeyCode::Char('r') => self.pending = Some(PendingOp::Replace),

            // Single-key Normal edits
            KeyCode::Char('x') | KeyCode::Delete => {
                let n = self.effective_count();
                let len = self.cur_len();
                if self.cursor_c < len {
                    // 2-step armed atomic safety when `x` hits a chip/footnote/image directly
                    if n == 1 {
                        if let Some(atom) = self.paragraphs[self.cursor_p].atomic_at(self.cursor_c)
                        {
                            let kind_name = atom.kind.kind_name();
                            if self.armed_atomic_delete != Some((self.cursor_p, self.cursor_c)) {
                                self.armed_atomic_delete = Some((self.cursor_p, self.cursor_c));
                                return DocEditorAction::Toast(format!(
                                    "Press x again to delete {kind_name}"
                                ));
                            }
                            self.armed_atomic_delete = None;
                        }
                    }
                    let end = (self.cursor_c + n).min(len);
                    self.apply_char_range_op('d', self.cursor_c, end);
                }
            }
            KeyCode::Char('X') => {
                let n = self.effective_count();
                if self.cursor_c > 0 {
                    let target_idx = self.cursor_c - 1;
                    // 2-step safety on atomic SmartChip / FootnoteRef / InlineImage / Suggestion!
                    if n == 1 {
                        if let Some(atom) = self.paragraphs[self.cursor_p].atomic_at(target_idx) {
                            let kind_name = atom.kind.kind_name();
                            if self.armed_atomic_delete != Some((self.cursor_p, target_idx)) {
                                self.armed_atomic_delete = Some((self.cursor_p, target_idx));
                                return DocEditorAction::Toast(format!(
                                    "Press X again to delete {kind_name}"
                                ));
                            }
                            self.armed_atomic_delete = None;
                        }
                    }
                    let start = self.cursor_c.saturating_sub(n);
                    self.apply_char_range_op('d', start, self.cursor_c);
                }
            }
            KeyCode::Char('s') => {
                let n = self.effective_count();
                let end = (self.cursor_c + n).min(self.cur_len());
                self.apply_char_range_op('c', self.cursor_c, end);
            }
            KeyCode::Char('S') => {
                let n = self.effective_count();
                self.apply_lines_op('c', n);
            }
            KeyCode::Char('~') => {
                let n = self.effective_count();
                let len = self.cur_len();
                if self.cursor_c < len {
                    self.push_undo();
                    let end = (self.cursor_c + n).min(len);
                    toggle_case_range(&mut self.paragraphs[self.cursor_p].text, self.cursor_c, end);
                    self.cursor_c = end.min(len.saturating_sub(1));
                    self.desired_col = self.cursor_c;
                    self.mark_dirty();
                }
            }
            KeyCode::Char('D') => {
                self.count_prefix = None;
                let end = self.cur_len();
                self.apply_char_range_op('d', self.cursor_c, end);
            }
            KeyCode::Char('C') => {
                self.count_prefix = None;
                let end = self.cur_len();
                self.apply_char_range_op('c', self.cursor_c, end);
            }
            KeyCode::Char('Y') => {
                let n = self.effective_count();
                self.apply_lines_op('y', n);
            }
            KeyCode::Char('p') => {
                let n = self.effective_count();
                self.paste_register(true, n);
            }
            KeyCode::Char('P') => {
                let n = self.effective_count();
                self.paste_register(false, n);
            }
            KeyCode::Char('u') => {
                let n = self.effective_count();
                let mut did = false;
                for _ in 0..n {
                    if self.undo() {
                        did = true;
                    }
                }
                if did {
                    return DocEditorAction::Toast("Undo".into());
                }
            }
            KeyCode::Char('v') => {
                self.count_prefix = None;
                self.mode = DocEditorMode::VisualChar {
                    anchor_p: self.cursor_p,
                    anchor_c: self.cursor_c,
                };
            }
            KeyCode::Char('V') => {
                self.count_prefix = None;
                self.mode = DocEditorMode::VisualLine {
                    anchor_p: self.cursor_p,
                };
            }
            _ => {
                self.count_prefix = None;
            }
        }
        DocEditorAction::None
    }

    fn handle_pending_op(&mut self, pending: PendingOp, key: KeyEvent) -> DocEditorAction {
        match pending {
            PendingOp::Goto => {
                let count = self.effective_count();
                match key.code {
                    KeyCode::Char('g') => {
                        self.cursor_p = count
                            .saturating_sub(1)
                            .min(self.paragraphs.len().saturating_sub(1));
                        self.clamp_cursor_col();
                    }
                    KeyCode::Char('e') => {
                        for _ in 0..count {
                            self.move_word_end_backward(false);
                        }
                    }
                    KeyCode::Char('E') => {
                        for _ in 0..count {
                            self.move_word_end_backward(true);
                        }
                    }
                    KeyCode::Char('_') => {
                        self.cursor_c = last_non_ws(&self.paragraphs[self.cursor_p].text);
                        self.desired_col = self.cursor_c;
                    }
                    KeyCode::Char('0') => {
                        self.cursor_c = 0;
                        self.desired_col = 0;
                    }
                    KeyCode::Char('^') => {
                        self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                        self.desired_col = self.cursor_c;
                    }
                    KeyCode::Char('$') => {
                        self.cursor_c = self.cur_len().saturating_sub(1);
                        self.desired_col = usize::MAX / 2;
                    }
                    KeyCode::Char('j') => {
                        self.move_wrapped_display_line(true, count);
                    }
                    KeyCode::Char('k') => {
                        self.move_wrapped_display_line(false, count);
                    }
                    KeyCode::Char('J') => {
                        // Join paragraphs without adding space
                        if self.cursor_p + 1 < self.paragraphs.len()
                            && self.paragraphs[self.cursor_p].table_cell.is_none()
                            && self.paragraphs[self.cursor_p + 1].table_cell.is_none()
                        {
                            self.push_undo();
                            for _ in 0..count {
                                if self.cursor_p + 1 >= self.paragraphs.len()
                                    || self.paragraphs[self.cursor_p + 1].table_cell.is_some()
                                {
                                    break;
                                }
                                let next = self.paragraphs.remove(self.cursor_p + 1);
                                let join_col = self.paragraphs[self.cursor_p].char_len();
                                append_paragraph_tail(&mut self.paragraphs[self.cursor_p], next);
                                self.cursor_c = join_col.min(self.cur_len().saturating_sub(1));
                            }
                            self.desired_col = self.cursor_c;
                            self.mark_dirty();
                        }
                    }
                    _ => {}
                }
            }
            PendingOp::Replace => {
                let count = self.effective_count();
                if let KeyCode::Char(ch) = key.code {
                    let len = self.cur_len();
                    if self.cursor_c + count <= len {
                        self.push_undo();
                        let p = &mut self.paragraphs[self.cursor_p];
                        let rep: String = std::iter::repeat_n(ch, count).collect();
                        replace_char_range_preserving_spans(
                            p,
                            self.cursor_c,
                            self.cursor_c + count,
                            &rep,
                        );
                        self.cursor_c = (self.cursor_c + count - 1).min(len.saturating_sub(1));
                        self.desired_col = self.cursor_c;
                        self.mark_dirty();
                    }
                }
            }
            PendingOp::FindChar { forward, till } => {
                let count = self.effective_count();
                if let KeyCode::Char(ch) = key.code {
                    self.last_find = Some((forward, till, ch));
                    for _ in 0..count {
                        self.apply_find_char(forward, till, ch);
                    }
                }
            }
            PendingOp::OpFindChar { op, forward, till } => {
                let count = self.effective_count();
                if let KeyCode::Char(ch) = key.code {
                    self.last_find = Some((forward, till, ch));
                    let start = self.cursor_c;
                    let mut pos = start;
                    for _ in 0..count {
                        if let Some(found) = find_char_in_line(
                            &self.paragraphs[self.cursor_p].text,
                            pos,
                            forward,
                            till,
                            ch,
                        ) {
                            pos = found;
                        } else {
                            return DocEditorAction::None;
                        }
                    }
                    if forward {
                        self.apply_char_range_op(op, start, (pos + 1).min(self.cur_len()));
                    } else {
                        self.apply_char_range_op(op, pos, start);
                    }
                }
            }
            PendingOp::OpGoto { op } => {
                let count = self.effective_count();
                match key.code {
                    KeyCode::Char('g') => {
                        let target_p = count
                            .saturating_sub(1)
                            .min(self.paragraphs.len().saturating_sub(1));
                        let lo = target_p.min(self.cursor_p);
                        let hi = target_p.max(self.cursor_p);
                        self.apply_para_range_op(op, lo, hi);
                    }
                    KeyCode::Char('e') | KeyCode::Char('E') => {
                        let big = key.code == KeyCode::Char('E');
                        let orig_p = self.cursor_p;
                        let orig_c = self.cursor_c;
                        for _ in 0..count {
                            self.move_word_end_backward(big);
                        }
                        if self.cursor_p == orig_p {
                            let s = self.cursor_c.min(orig_c);
                            let e = (self.cursor_c.max(orig_c) + 1).min(self.cur_len());
                            self.cursor_c = orig_c;
                            self.apply_char_range_op(op, s, e);
                        }
                    }
                    _ => {}
                }
            }
            PendingOp::Delete
            | PendingOp::Change
            | PendingOp::Yank
            | PendingOp::Indent
            | PendingOp::Outdent => {
                let op_ch = match pending {
                    PendingOp::Delete => 'd',
                    PendingOp::Change => 'c',
                    PendingOp::Yank => 'y',
                    PendingOp::Indent => '>',
                    _ => '<',
                };
                // Allow operator-motion counts like `d2w`, `2d3w`!
                if let KeyCode::Char(d @ '0'..='9') = key.code {
                    if d != '0' || self.op_count.is_some() {
                        let digit = (d as u8 - b'0') as usize;
                        let next = self
                            .op_count
                            .unwrap_or(0)
                            .saturating_mul(10)
                            .saturating_add(digit)
                            .min(9999);
                        self.op_count = Some(next.max(1));
                        self.pending = Some(pending);
                        return DocEditorAction::None;
                    }
                }
                match key.code {
                    KeyCode::Char('i') => {
                        self.pending = Some(PendingOp::TextObject {
                            op: op_ch,
                            inner: true,
                        });
                    }
                    KeyCode::Char('a') => {
                        self.pending = Some(PendingOp::TextObject {
                            op: op_ch,
                            inner: false,
                        });
                    }
                    KeyCode::Char('g') => {
                        self.pending = Some(PendingOp::OpGoto { op: op_ch });
                    }
                    KeyCode::Char('f') => {
                        self.pending = Some(PendingOp::OpFindChar {
                            op: op_ch,
                            forward: true,
                            till: false,
                        });
                    }
                    KeyCode::Char('F') => {
                        self.pending = Some(PendingOp::OpFindChar {
                            op: op_ch,
                            forward: false,
                            till: false,
                        });
                    }
                    KeyCode::Char('t') => {
                        self.pending = Some(PendingOp::OpFindChar {
                            op: op_ch,
                            forward: true,
                            till: true,
                        });
                    }
                    KeyCode::Char('T') => {
                        self.pending = Some(PendingOp::OpFindChar {
                            op: op_ch,
                            forward: false,
                            till: true,
                        });
                    }
                    KeyCode::Char(c) if c == op_ch => {
                        let count = self.effective_count();
                        self.apply_lines_op(op_ch, count);
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        let count = self.effective_count();
                        let hi =
                            (self.cursor_p + count).min(self.paragraphs.len().saturating_sub(1));
                        self.apply_para_range_op(op_ch, self.cursor_p, hi);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        let count = self.effective_count();
                        let lo = self.cursor_p.saturating_sub(count);
                        self.apply_para_range_op(op_ch, lo, self.cursor_p);
                    }
                    KeyCode::Char('G') => {
                        let _ = self.effective_count();
                        let hi = self.paragraphs.len().saturating_sub(1);
                        self.apply_para_range_op(op_ch, self.cursor_p, hi);
                    }
                    KeyCode::Char('{') => {
                        let count = self.effective_count();
                        let orig = self.cursor_p;
                        for _ in 0..count {
                            self.move_blank_paragraph(false);
                        }
                        let lo = self.cursor_p;
                        self.cursor_p = orig;
                        self.apply_para_range_op(op_ch, lo, orig);
                    }
                    KeyCode::Char('}') => {
                        let count = self.effective_count();
                        let orig = self.cursor_p;
                        for _ in 0..count {
                            self.move_blank_paragraph(true);
                        }
                        let hi = self.cursor_p;
                        self.cursor_p = orig;
                        self.apply_para_range_op(op_ch, orig, hi);
                    }
                    KeyCode::Char('w') | KeyCode::Char('W') => {
                        let big = key.code == KeyCode::Char('W');
                        let count = self.effective_count();
                        let mut end = self.cursor_c;
                        for _ in 0..count {
                            end = next_word_start_kind(
                                &self.paragraphs[self.cursor_p].text,
                                end,
                                big,
                            );
                        }
                        self.apply_char_range_op(op_ch, self.cursor_c, end);
                    }
                    KeyCode::Char('e') | KeyCode::Char('E') => {
                        let big = key.code == KeyCode::Char('E');
                        let count = self.effective_count();
                        let mut end = self.cursor_c;
                        for _ in 0..count {
                            end =
                                next_word_end_kind(&self.paragraphs[self.cursor_p].text, end, big);
                        }
                        self.apply_char_range_op(
                            op_ch,
                            self.cursor_c,
                            (end + 1).min(self.cur_len()),
                        );
                    }
                    KeyCode::Char('b') | KeyCode::Char('B') => {
                        let big = key.code == KeyCode::Char('B');
                        let count = self.effective_count();
                        let mut start = self.cursor_c;
                        for _ in 0..count {
                            start = prev_word_start_kind(
                                &self.paragraphs[self.cursor_p].text,
                                start,
                                big,
                            );
                        }
                        self.apply_char_range_op(op_ch, start, self.cursor_c);
                    }
                    KeyCode::Char('$') => {
                        let _ = self.effective_count();
                        self.apply_char_range_op(op_ch, self.cursor_c, self.cur_len());
                    }
                    KeyCode::Char('0') => {
                        let _ = self.effective_count();
                        self.apply_char_range_op(op_ch, 0, self.cursor_c);
                    }
                    KeyCode::Char('^') | KeyCode::Char('_') => {
                        let _ = self.effective_count();
                        let f = first_non_ws(&self.paragraphs[self.cursor_p].text);
                        let (s, e) = if f <= self.cursor_c {
                            (f, self.cursor_c)
                        } else {
                            (self.cursor_c, f)
                        };
                        self.apply_char_range_op(op_ch, s, e);
                    }
                    KeyCode::Char('h') | KeyCode::Left => {
                        let count = self.effective_count();
                        let start = self.cursor_c.saturating_sub(count);
                        if start < self.cursor_c {
                            self.apply_char_range_op(op_ch, start, self.cursor_c);
                        }
                    }
                    KeyCode::Char('l') | KeyCode::Right => {
                        let count = self.effective_count();
                        let end = (self.cursor_c + count).min(self.cur_len());
                        if end > self.cursor_c {
                            self.apply_char_range_op(op_ch, self.cursor_c, end);
                        }
                    }
                    KeyCode::Char('(') => {
                        let count = self.effective_count();
                        let (orig_p, orig_c) = (self.cursor_p, self.cursor_c);
                        for _ in 0..count {
                            self.move_sentence(false);
                        }
                        let (np, nc) = (self.cursor_p, self.cursor_c);
                        self.cursor_p = orig_p;
                        self.cursor_c = orig_c;
                        if np == orig_p {
                            self.apply_char_range_op(op_ch, nc.min(orig_c), nc.max(orig_c));
                        } else {
                            self.apply_para_range_op(op_ch, np.min(orig_p), np.max(orig_p));
                        }
                    }
                    KeyCode::Char(')') => {
                        let count = self.effective_count();
                        let (orig_p, orig_c) = (self.cursor_p, self.cursor_c);
                        for _ in 0..count {
                            self.move_sentence(true);
                        }
                        let (np, nc) = (self.cursor_p, self.cursor_c);
                        self.cursor_p = orig_p;
                        self.cursor_c = orig_c;
                        if np == orig_p {
                            self.apply_char_range_op(op_ch, orig_c.min(nc), orig_c.max(nc));
                        } else {
                            self.apply_para_range_op(op_ch, orig_p.min(np), orig_p.max(np));
                        }
                    }
                    KeyCode::Char('-') => {
                        let count = self.effective_count();
                        let lo = self.cursor_p.saturating_sub(count);
                        self.apply_para_range_op(op_ch, lo, self.cursor_p);
                    }
                    KeyCode::Char('+') => {
                        let count = self.effective_count();
                        let hi =
                            (self.cursor_p + count).min(self.paragraphs.len().saturating_sub(1));
                        self.apply_para_range_op(op_ch, self.cursor_p, hi);
                    }
                    KeyCode::Char('|') => {
                        let target_col =
                            self.effective_count().saturating_sub(1).min(self.cur_len());
                        let (s, e) = if target_col <= self.cursor_c {
                            (target_col, self.cursor_c)
                        } else {
                            (self.cursor_c, target_col)
                        };
                        self.apply_char_range_op(op_ch, s, e);
                    }
                    KeyCode::Char('%') => {
                        let _ = self.effective_count();
                        let orig = self.cursor_c;
                        self.move_matching_bracket();
                        let target = self.cursor_c;
                        self.cursor_c = orig;
                        if target != orig {
                            let s = orig.min(target);
                            let e = (orig.max(target) + 1).min(self.cur_len());
                            self.apply_char_range_op(op_ch, s, e);
                        }
                    }
                    _ => {
                        self.count_prefix = None;
                        self.op_count = None;
                    }
                }
            }
            PendingOp::TextObject { op, inner } => {
                let _ = self.effective_count();
                if let KeyCode::Char(obj) = key.code {
                    if obj == 'p' {
                        let (lo, hi) = self.contiguous_paragraph_block_range(inner);
                        self.apply_para_range_op(op, lo, hi);
                    } else if let Some((s, e)) = resolve_text_object(
                        &self.paragraphs[self.cursor_p].text,
                        self.cursor_c,
                        obj,
                        inner,
                    ) {
                        self.apply_char_range_op(op, s, e);
                    }
                }
            }
            PendingOp::VisualTextObject { inner } => {
                if let KeyCode::Char(obj) = key.code {
                    if obj == 'p' {
                        let (lo, hi) = self.contiguous_paragraph_block_range(inner);
                        self.mode = DocEditorMode::VisualLine { anchor_p: lo };
                        self.cursor_p = hi;
                        self.clamp_cursor_col();
                    } else if let Some((s, e)) = resolve_text_object(
                        &self.paragraphs[self.cursor_p].text,
                        self.cursor_c,
                        obj,
                        inner,
                    ) {
                        if e > s {
                            self.mode = DocEditorMode::VisualChar {
                                anchor_p: self.cursor_p,
                                anchor_c: s,
                            };
                            self.cursor_c = e - 1;
                            self.desired_col = self.cursor_c;
                        }
                    }
                }
            }
            PendingOp::VisualReplace => {
                if let KeyCode::Char(ch) = key.code {
                    if let Some(((sp, sc), (ep, ec))) = self.visual_bounds() {
                        self.push_undo();
                        for (pi, p) in self.paragraphs.iter_mut().enumerate().take(ep + 1).skip(sp)
                        {
                            let s = if pi == sp { sc.min(p.char_len()) } else { 0 };
                            let e = if pi == ep {
                                ec.min(p.char_len())
                            } else {
                                p.char_len()
                            };
                            if e > s {
                                let rep: String = std::iter::repeat_n(ch, e - s).collect();
                                replace_char_range_preserving_spans(p, s, e, &rep);
                            }
                        }
                        self.cursor_p = sp;
                        self.cursor_c = sc;
                        self.mode = DocEditorMode::Normal;
                        self.clamp_cursor_col();
                        self.mark_dirty();
                    }
                }
            }
        }
        DocEditorAction::None
    }

    // -----------------------------------------------------------------------
    // Visual Mode (`VisualChar` & `VisualLine`)
    // -----------------------------------------------------------------------

    /// Normalized inclusive-start / exclusive-end bounds `((start_p, start_c), (end_p, end_c_excl))`
    /// for the active Visual selection.
    pub fn visual_bounds(&self) -> Option<((usize, usize), (usize, usize))> {
        match self.mode {
            DocEditorMode::VisualChar { anchor_p, anchor_c } => {
                let (p1, c1, p2, c2) = if (anchor_p, anchor_c) <= (self.cursor_p, self.cursor_c) {
                    (anchor_p, anchor_c, self.cursor_p, self.cursor_c)
                } else {
                    (self.cursor_p, self.cursor_c, anchor_p, anchor_c)
                };
                let p2_len = self.paragraphs.get(p2).map(|p| p.char_len()).unwrap_or(0);
                Some(((p1, c1), (p2, (c2 + 1).min(p2_len))))
            }
            DocEditorMode::VisualLine { anchor_p } => {
                let lo = anchor_p.min(self.cursor_p);
                let hi = anchor_p.max(self.cursor_p);
                let hi_len = self.paragraphs.get(hi).map(|p| p.char_len()).unwrap_or(0);
                Some(((lo, 0), (hi, hi_len)))
            }
            _ => None,
        }
    }

    fn handle_visual_key(&mut self, key: KeyEvent) -> DocEditorAction {
        if let Some(pending) = self.pending.take() {
            return self.handle_pending_op(pending, key);
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            let step_half = (self.view_height / 2).max(1);
            let step_full = ((self.view_height * 4) / 5).max(1);
            match key.code {
                KeyCode::Char('d') => self.move_para_delta(step_half as isize),
                KeyCode::Char('u') => self.move_para_delta(-(step_half as isize)),
                KeyCode::Char('f') => self.move_para_delta(step_full as isize),
                KeyCode::Char('b') => self.move_para_delta(-(step_full as isize)),
                _ => {}
            }
            return DocEditorAction::None;
        }

        match key.code {
            KeyCode::Esc => {
                self.mode = DocEditorMode::Normal;
                self.clamp_cursor_col();
            }
            KeyCode::Char('v') => match self.mode {
                DocEditorMode::VisualChar { .. } => self.mode = DocEditorMode::Normal,
                DocEditorMode::VisualLine { anchor_p } => {
                    self.mode = DocEditorMode::VisualChar {
                        anchor_p,
                        anchor_c: 0,
                    };
                }
                _ => {}
            },
            KeyCode::Char('V') => match self.mode {
                DocEditorMode::VisualLine { .. } => self.mode = DocEditorMode::Normal,
                DocEditorMode::VisualChar { anchor_p, .. } => {
                    self.mode = DocEditorMode::VisualLine { anchor_p };
                }
                _ => {}
            },
            KeyCode::Char('o') | KeyCode::Char('O') => {
                // Swap anchor and cursor ends!
                match self.mode {
                    DocEditorMode::VisualChar { anchor_p, anchor_c } => {
                        self.mode = DocEditorMode::VisualChar {
                            anchor_p: self.cursor_p,
                            anchor_c: self.cursor_c,
                        };
                        self.cursor_p = anchor_p;
                        self.cursor_c = anchor_c;
                        self.desired_col = self.cursor_c;
                    }
                    DocEditorMode::VisualLine { anchor_p } => {
                        self.mode = DocEditorMode::VisualLine {
                            anchor_p: self.cursor_p,
                        };
                        self.cursor_p = anchor_p;
                        self.clamp_cursor_col();
                    }
                    _ => {}
                }
            }
            KeyCode::Char('i') => {
                self.pending = Some(PendingOp::VisualTextObject { inner: true });
            }
            KeyCode::Char('a') => {
                self.pending = Some(PendingOp::VisualTextObject { inner: false });
            }
            KeyCode::Char('I') => {
                if let Some(((sp, sc), _)) = self.visual_bounds() {
                    self.cursor_p = sp;
                    self.cursor_c = sc;
                    self.enter_insert_mode();
                }
            }
            KeyCode::Char('A') => {
                if let Some((_, (ep, ec))) = self.visual_bounds() {
                    self.cursor_p = ep;
                    self.cursor_c = ec;
                    self.enter_insert_mode();
                }
            }
            KeyCode::Char('r') => {
                self.pending = Some(PendingOp::VisualReplace);
            }
            KeyCode::Char('t') => {
                // If Visual selection spans multiple cells in the same table, merge rectangle!
                if let Some(((sp, _), (ep, _))) = self.visual_bounds() {
                    let mut tb_id = None;
                    let mut ts_idx = 0i64;
                    let mut min_r = usize::MAX;
                    let mut max_r = 0usize;
                    let mut min_c = usize::MAX;
                    let mut max_c = 0usize;
                    let mut all_same_table = true;
                    for p in self.paragraphs.iter().take(ep + 1).skip(sp) {
                        if let Some((b, ts, r, c)) = p.table_cell {
                            if tb_id.is_some_and(|prev| prev != b) {
                                all_same_table = false;
                                break;
                            }
                            tb_id = Some(b);
                            ts_idx = ts;
                            min_r = min_r.min(r);
                            max_r = max_r.max(r);
                            min_c = min_c.min(c);
                            max_c = max_c.max(c);
                        } else {
                            all_same_table = false;
                            break;
                        }
                    }
                    if all_same_table {
                        if let Some(tb) = tb_id {
                            let rspan = max_r - min_r + 1;
                            let cspan = max_c - min_c + 1;
                            if rspan > 1 || cspan > 1 {
                                self.mode = DocEditorMode::Normal;
                                return DocEditorAction::MergeVisualTableCells {
                                    table_block_idx: tb,
                                    table_start_index: ts_idx,
                                    row: min_r,
                                    col: min_c,
                                    row_span: rspan,
                                    col_span: cspan,
                                };
                            }
                        }
                    }
                }
            }
            // Motions in Visual
            KeyCode::Char('h') | KeyCode::Left => {
                self.cursor_c = self.cursor_c.saturating_sub(1);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len().saturating_sub(1));
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_para_delta(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_para_delta(-1),
            KeyCode::Char('w') => self.move_word_forward(false),
            KeyCode::Char('W') => self.move_word_forward(true),
            KeyCode::Char('b') => self.move_word_backward(false),
            KeyCode::Char('B') => self.move_word_backward(true),
            KeyCode::Char('e') => self.move_word_end(false),
            KeyCode::Char('E') => self.move_word_end(true),
            KeyCode::Char('0') | KeyCode::Home => {
                self.cursor_c = 0;
                self.desired_col = 0;
            }
            KeyCode::Char('^') | KeyCode::Char('_') => {
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
            KeyCode::Char('$') | KeyCode::End => {
                self.cursor_c = self.cur_len().saturating_sub(1);
                self.desired_col = usize::MAX / 2;
            }
            KeyCode::Char('{') => self.move_blank_paragraph(false),
            KeyCode::Char('}') => self.move_blank_paragraph(true),
            KeyCode::Char('%') => self.move_matching_bracket(),
            KeyCode::Char('G') => {
                self.cursor_p = self.paragraphs.len().saturating_sub(1);
                self.clamp_cursor_col();
            }
            KeyCode::Char('g') => {
                self.cursor_p = 0;
                self.clamp_cursor_col();
            }
            KeyCode::Char('>') => {
                if let Some(((sp, _), (ep, _))) = self.visual_bounds() {
                    self.mode = DocEditorMode::Normal;
                    self.apply_para_range_op('>', sp, ep);
                }
            }
            KeyCode::Char('<') => {
                if let Some(((sp, _), (ep, _))) = self.visual_bounds() {
                    self.mode = DocEditorMode::Normal;
                    self.apply_para_range_op('<', sp, ep);
                }
            }
            KeyCode::Char('u') | KeyCode::Char('U') | KeyCode::Char('~') => {
                if let Some(((sp, sc), (ep, ec))) = self.visual_bounds() {
                    self.push_undo();
                    for (pi, p) in self.paragraphs.iter_mut().enumerate().take(ep + 1).skip(sp) {
                        let s = if pi == sp { sc.min(p.char_len()) } else { 0 };
                        let e = if pi == ep {
                            ec.min(p.char_len())
                        } else {
                            p.char_len()
                        };
                        match key.code {
                            KeyCode::Char('u') => transform_case_range(&mut p.text, s, e, false),
                            KeyCode::Char('U') => transform_case_range(&mut p.text, s, e, true),
                            _ => toggle_case_range(&mut p.text, s, e),
                        }
                    }
                    self.cursor_p = sp;
                    self.cursor_c = sc;
                    self.mode = DocEditorMode::Normal;
                    self.clamp_cursor_col();
                    self.mark_dirty();
                }
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                // Replace Visual selection with yank_register!
                let reg_text = self.yank_register.text.clone();
                if !reg_text.is_empty() {
                    if let Some(((sp, sc), (ep, ec))) = self.visual_bounds() {
                        self.push_undo();
                        self.delete_visual_bounds_inner(sp, sc, ep, ec, false);
                        self.insert_styled_str_at_cursor_pos(
                            self.cursor_p,
                            self.cursor_c,
                            &reg_text,
                        );
                        self.mode = DocEditorMode::Normal;
                        self.clamp_cursor_col();
                        self.mark_dirty();
                    }
                }
            }
            KeyCode::Char('d')
            | KeyCode::Char('x')
            | KeyCode::Char('c')
            | KeyCode::Char('s')
            | KeyCode::Char('y') => {
                let op = match key.code {
                    KeyCode::Char('c') | KeyCode::Char('s') => 'c',
                    KeyCode::Char('y') => 'y',
                    _ => 'd',
                };
                let is_line = matches!(self.mode, DocEditorMode::VisualLine { .. });
                if let Some(((sp, sc), (ep, ec))) = self.visual_bounds() {
                    if is_line {
                        self.mode = DocEditorMode::Normal;
                        self.apply_para_range_op(op, sp, ep);
                    } else if sp == ep {
                        self.mode = DocEditorMode::Normal;
                        self.apply_char_range_op(op, sc, ec);
                    } else {
                        // Multi-paragraph VisualChar yank / delete / change!
                        let mut parts = Vec::new();
                        for (pi, p) in self.paragraphs.iter().enumerate().take(ep + 1).skip(sp) {
                            let s = if pi == sp { sc.min(p.char_len()) } else { 0 };
                            let e = if pi == ep {
                                ec.min(p.char_len())
                            } else {
                                p.char_len()
                            };
                            parts.push(
                                p.text
                                    .chars()
                                    .skip(s)
                                    .take(e.saturating_sub(s))
                                    .collect::<String>(),
                            );
                        }
                        let yanked = parts.join("\n");
                        self.yank_register = RegisterContent {
                            text: yanked.clone(),
                            linewise: false,
                            paragraphs: Vec::new(),
                            char_styles: Vec::new(),
                        };
                        let _ = copy_to_clipboard(&yanked);
                        if op == 'd' || op == 'c' {
                            self.push_undo();
                            self.delete_visual_bounds_inner(sp, sc, ep, ec, false);
                            self.mark_dirty();
                        }
                        if op == 'c' {
                            self.mode = DocEditorMode::Insert;
                            self.in_insert_burst = true;
                        } else {
                            self.mode = DocEditorMode::Normal;
                            self.clamp_cursor_col();
                        }
                    }
                }
            }
            _ => {}
        }
        DocEditorAction::None
    }

    fn delete_visual_bounds_inner(
        &mut self,
        sp: usize,
        sc: usize,
        ep: usize,
        ec: usize,
        _linewise: bool,
    ) {
        if sp == ep {
            remove_char_range_preserving_spans(&mut self.paragraphs[sp], sc, ec);
            self.cursor_p = sp;
            self.cursor_c = sc;
        } else {
            // Keep prefix of `sp`, keep suffix of `ep`, merge `ep` suffix into `sp`, remove middle!
            let tail = self.split_paragraph_content(ep, ec);
            let sp_len = self.paragraphs[sp].char_len();
            remove_char_range_preserving_spans(&mut self.paragraphs[sp], sc, sp_len);
            append_paragraph_tail(&mut self.paragraphs[sp], tail);
            for pi in (sp + 1..=ep).rev() {
                if self.paragraphs[pi].table_cell.is_none() {
                    self.paragraphs.remove(pi);
                } else {
                    self.paragraphs[pi].text.clear();
                    self.paragraphs[pi].formats.clear();
                    self.paragraphs[pi].atomics.clear();
                }
            }
            self.cursor_p = sp;
            self.cursor_c = sc;
        }
    }

    // -----------------------------------------------------------------------
    // Motion Helpers
    // -----------------------------------------------------------------------

    fn move_para_delta(&mut self, delta: isize) {
        let target = if delta >= 0 {
            self.cursor_p
                .saturating_add(delta as usize)
                .min(self.paragraphs.len().saturating_sub(1))
        } else {
            self.cursor_p.saturating_sub((-delta) as usize)
        };
        self.cursor_p = target;
        let max_c = if self.mode == DocEditorMode::Insert {
            self.cur_len()
        } else {
            self.cur_len().saturating_sub(1)
        };
        self.cursor_c = self.desired_col.min(max_c);
    }

    fn move_wrapped_display_line(&mut self, down: bool, count: usize) {
        if self.wrapped_line_map.is_empty() {
            self.move_para_delta(if down {
                count as isize
            } else {
                -(count as isize)
            });
            return;
        }
        let cur_idx = self
            .wrapped_line_map
            .iter()
            .position(|&(p, s, e)| {
                p == self.cursor_p && self.cursor_c >= s && (self.cursor_c < e || s == e)
            })
            .or_else(|| {
                self.wrapped_line_map
                    .iter()
                    .rposition(|&(p, _, _)| p == self.cursor_p)
            });
        let Some(idx) = cur_idx else {
            self.move_para_delta(if down {
                count as isize
            } else {
                -(count as isize)
            });
            return;
        };
        let target_idx = if down {
            (idx + count).min(self.wrapped_line_map.len().saturating_sub(1))
        } else {
            idx.saturating_sub(count)
        };
        let (_, cur_s, _) = self.wrapped_line_map[idx];
        let rel_col = self.cursor_c.saturating_sub(cur_s);
        let (tp, ts, te) = self.wrapped_line_map[target_idx];
        self.cursor_p = tp;
        let seg_len = te.saturating_sub(ts);
        self.cursor_c =
            (ts + rel_col.min(seg_len.saturating_sub(1))).min(self.cur_len().saturating_sub(1));
        self.desired_col = self.cursor_c;
    }

    fn move_word_forward(&mut self, big: bool) {
        let len = self.cur_len();
        let next = next_word_start_kind(&self.paragraphs[self.cursor_p].text, self.cursor_c, big);
        if next < len {
            self.cursor_c = next;
        } else if self.cursor_p + 1 < self.paragraphs.len() {
            self.cursor_p += 1;
            self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
        } else {
            self.cursor_c = len.saturating_sub(1);
        }
        self.desired_col = self.cursor_c;
    }

    fn move_word_backward(&mut self, big: bool) {
        if self.cursor_c == 0 && self.cursor_p > 0 {
            self.cursor_p -= 1;
            let len = self.cur_len();
            self.cursor_c = prev_word_start_kind(&self.paragraphs[self.cursor_p].text, len, big);
        } else {
            self.cursor_c =
                prev_word_start_kind(&self.paragraphs[self.cursor_p].text, self.cursor_c, big);
        }
        self.desired_col = self.cursor_c;
    }

    fn move_word_end(&mut self, big: bool) {
        let len = self.cur_len();
        if self.cursor_c + 1 >= len && self.cursor_p + 1 < self.paragraphs.len() {
            self.cursor_p += 1;
            self.cursor_c = next_word_end_kind(&self.paragraphs[self.cursor_p].text, 0, big);
        } else {
            self.cursor_c =
                next_word_end_kind(&self.paragraphs[self.cursor_p].text, self.cursor_c, big);
        }
        self.desired_col = self.cursor_c;
    }

    fn move_word_end_backward(&mut self, big: bool) {
        let chars: Vec<char> = self.paragraphs[self.cursor_p].text.chars().collect();
        if chars.is_empty() || self.cursor_c == 0 {
            if self.cursor_p > 0 {
                self.cursor_p -= 1;
                self.cursor_c = last_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
            return;
        }
        let mut i = self.cursor_c.min(chars.len() - 1);
        let start_kind = word_class(chars[i], big);
        while i > 0 && word_class(chars[i], big) == start_kind && !chars[i].is_whitespace() {
            i -= 1;
        }
        while i > 0 && chars[i].is_whitespace() {
            i -= 1;
        }
        self.cursor_c = i;
        self.desired_col = self.cursor_c;
    }

    fn move_blank_paragraph(&mut self, forward: bool) {
        let n = self.paragraphs.len();
        if n <= 1 {
            return;
        }
        if forward {
            let mut i = self.cursor_p + 1;
            while i < n && self.paragraphs[i].text.trim().is_empty() {
                i += 1;
            }
            while i < n && !self.paragraphs[i].text.trim().is_empty() {
                i += 1;
            }
            self.cursor_p = i.min(n - 1);
        } else {
            let mut i = self.cursor_p.saturating_sub(1);
            while i > 0 && self.paragraphs[i].text.trim().is_empty() {
                i -= 1;
            }
            while i > 0 && !self.paragraphs[i].text.trim().is_empty() {
                i -= 1;
            }
            self.cursor_p = i;
        }
        self.cursor_c = 0;
        self.desired_col = 0;
    }

    fn move_sentence(&mut self, forward: bool) {
        let chars: Vec<char> = self.paragraphs[self.cursor_p].text.chars().collect();
        if forward {
            for i in (self.cursor_c + 1)..chars.len() {
                if matches!(chars[i - 1], '.' | '!' | '?') && chars[i].is_whitespace() {
                    let mut j = i;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j < chars.len() {
                        self.cursor_c = j;
                        self.desired_col = j;
                        return;
                    }
                }
            }
            if self.cursor_p + 1 < self.paragraphs.len() {
                self.cursor_p += 1;
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.desired_col = self.cursor_c;
            }
        } else {
            for i in (1..self.cursor_c).rev() {
                if matches!(chars[i - 1], '.' | '!' | '?') && chars[i].is_whitespace() {
                    let mut j = i;
                    while j < self.cursor_c && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j < self.cursor_c {
                        self.cursor_c = j;
                        self.desired_col = j;
                        return;
                    }
                }
            }
            if self.cursor_c > 0 {
                self.cursor_c = 0;
                self.desired_col = 0;
            } else if self.cursor_p > 0 {
                self.cursor_p -= 1;
                self.cursor_c = 0;
                self.desired_col = 0;
            }
        }
    }

    fn move_matching_bracket(&mut self) {
        let chars: Vec<char> = self.paragraphs[self.cursor_p].text.chars().collect();
        if chars.is_empty() {
            return;
        }
        let pos = self.cursor_c.min(chars.len() - 1);
        let bracket_idx = (pos..chars.len())
            .find(|&i| matches!(chars[i], '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'));
        let Some(bi) = bracket_idx else {
            return;
        };
        let (open, close, fwd) = match chars[bi] {
            '(' => ('(', ')', true),
            ')' => ('(', ')', false),
            '[' => ('[', ']', true),
            ']' => ('[', ']', false),
            '{' => ('{', '}', true),
            '}' => ('{', '}', false),
            '<' => ('<', '>', true),
            '>' => ('<', '>', false),
            _ => return,
        };
        let mut depth = 0i32;
        if fwd {
            for (i, &ch) in chars.iter().enumerate().skip(bi) {
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        self.cursor_c = i;
                        self.desired_col = i;
                        return;
                    }
                }
            }
        } else {
            for i in (0..=bi).rev() {
                if chars[i] == close {
                    depth += 1;
                } else if chars[i] == open {
                    depth -= 1;
                    if depth == 0 {
                        self.cursor_c = i;
                        self.desired_col = i;
                        return;
                    }
                }
            }
        }
    }

    fn apply_find_char(&mut self, forward: bool, till: bool, ch: char) {
        if let Some(pos) = find_char_in_line(
            &self.paragraphs[self.cursor_p].text,
            self.cursor_c,
            forward,
            till,
            ch,
        ) {
            self.cursor_c = pos;
            self.desired_col = pos;
        }
    }

    fn contiguous_paragraph_block_range(&self, inner: bool) -> (usize, usize) {
        let n = self.paragraphs.len();
        if n == 0 {
            return (0, 0);
        }
        let cur_blank = self.paragraphs[self.cursor_p].text.trim().is_empty();
        let mut lo = self.cursor_p;
        while lo > 0 && self.paragraphs[lo - 1].text.trim().is_empty() == cur_blank {
            lo -= 1;
        }
        let mut hi = self.cursor_p;
        while hi + 1 < n && self.paragraphs[hi + 1].text.trim().is_empty() == cur_blank {
            hi += 1;
        }
        if !inner && hi + 1 < n && self.paragraphs[hi + 1].text.trim().is_empty() {
            hi += 1;
        }
        (lo, hi)
    }

    // -----------------------------------------------------------------------
    // Operator Execution (`d`, `c`, `y`, `>`, `<`) & Paste
    // -----------------------------------------------------------------------

    fn apply_lines_op(&mut self, op: char, count: usize) {
        let hi =
            (self.cursor_p + count.saturating_sub(1)).min(self.paragraphs.len().saturating_sub(1));
        self.apply_para_range_op(op, self.cursor_p, hi);
    }

    fn apply_para_range_op(&mut self, op: char, lo: usize, hi: usize) {
        let lo = lo.min(self.paragraphs.len().saturating_sub(1));
        let hi = hi.min(self.paragraphs.len().saturating_sub(1));
        if lo > hi {
            return;
        }

        if op == '>' || op == '<' {
            self.push_undo();
            for p in &mut self.paragraphs[lo..=hi] {
                if op == '>' {
                    if p.bullet_ordered.is_none() {
                        p.bullet_ordered = Some(false);
                        p.bullet_nesting = 0;
                    } else {
                        p.bullet_nesting = (p.bullet_nesting + 1).min(8);
                    }
                } else if p.bullet_ordered.is_some() {
                    if p.bullet_nesting > 0 {
                        p.bullet_nesting -= 1;
                    } else {
                        p.bullet_ordered = None;
                    }
                }
            }
            self.mark_dirty();
            return;
        }

        let sliced_paras: Vec<EditableParagraph> = self.paragraphs[lo..=hi].to_vec();
        let plain: String = sliced_paras
            .iter()
            .map(EditableParagraph::display_plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        self.yank_register = RegisterContent {
            text: plain.clone(),
            linewise: true,
            paragraphs: sliced_paras,
            char_styles: Vec::new(),
        };
        let _ = copy_to_clipboard(&plain);

        if op == 'y' {
            return;
        }
        self.push_undo();
        if op == 'c' {
            for pi in (lo + 1..=hi).rev() {
                if self.paragraphs[pi].table_cell.is_none() {
                    self.paragraphs.remove(pi);
                } else {
                    self.paragraphs[pi].text.clear();
                    self.paragraphs[pi].formats.clear();
                    self.paragraphs[pi].atomics.clear();
                }
            }
            self.paragraphs[lo].text.clear();
            self.paragraphs[lo].formats.clear();
            self.paragraphs[lo].atomics.clear();
            self.cursor_p = lo;
            self.cursor_c = 0;
            self.desired_col = 0;
            self.mode = DocEditorMode::Insert;
            self.in_insert_burst = true;
        } else if op == 'd' {
            for pi in (lo..=hi).rev() {
                if self.paragraphs.len() > 1 && self.paragraphs[pi].table_cell.is_none() {
                    self.paragraphs.remove(pi);
                } else {
                    self.paragraphs[pi].text.clear();
                    self.paragraphs[pi].formats.clear();
                    self.paragraphs[pi].atomics.clear();
                }
            }
            self.cursor_p = lo.min(self.paragraphs.len().saturating_sub(1));
            self.cursor_c = 0;
            self.desired_col = 0;
        }
        self.mark_dirty();
    }

    fn apply_char_range_op(&mut self, op: char, start: usize, end: usize) {
        if op == '>' || op == '<' {
            self.apply_para_range_op(op, self.cursor_p, self.cursor_p);
            return;
        }
        if end <= start {
            if op == 'c' {
                self.enter_insert_mode();
            }
            return;
        }
        let p = &self.paragraphs[self.cursor_p];
        let chars: Vec<char> = p.text.chars().collect();
        let styles = p.char_styles();
        let s = start.min(chars.len());
        let e = end.min(chars.len());
        let slice: String = chars[s..e].iter().collect();
        let slice_styles = styles[s..e].to_vec();
        let clip_text: String = slice
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if c == ATOMIC_SENTINEL {
                    p.atomic_at(s + i)
                        .map(|a| a.kind.display_label())
                        .unwrap_or_default()
                } else {
                    c.to_string()
                }
            })
            .collect();
        self.yank_register = RegisterContent {
            text: slice,
            linewise: false,
            paragraphs: Vec::new(),
            char_styles: slice_styles,
        };
        let _ = copy_to_clipboard(&clip_text);
        if op == 'y' {
            return;
        }
        self.push_undo();
        remove_char_range_preserving_spans(&mut self.paragraphs[self.cursor_p], s, e);
        self.cursor_c = s;
        if op == 'c' {
            self.mode = DocEditorMode::Insert;
            self.in_insert_burst = true;
            self.last_insert_at = Some(Instant::now());
        } else {
            self.clamp_cursor_col();
        }
        self.desired_col = self.cursor_c;
        self.mark_dirty();
    }

    fn paste_register(&mut self, after: bool, count: usize) {
        if self.yank_register.text.is_empty() && self.yank_register.paragraphs.is_empty() {
            return;
        }
        self.push_undo();
        if self.yank_register.linewise && !self.yank_register.paragraphs.is_empty() {
            let mut insert_at = if after {
                self.cursor_p + 1
            } else {
                self.cursor_p
            };
            let first_inserted = insert_at;
            let src = self.yank_register.paragraphs.clone();
            for _ in 0..count {
                for sp in &src {
                    let new_key = format!("new:{}", self.next_new_id);
                    self.next_new_id += 1;
                    let mut cloned = sp.clone();
                    cloned.key = new_key;
                    cloned.orig_start_index = None;
                    cloned.orig_end_index = None;
                    cloned.table_cell = self.paragraphs[self.cursor_p].table_cell;
                    // Strip raw sentinels when duplicating paragraphs
                    if cloned.text.contains(ATOMIC_SENTINEL) {
                        cloned.text = cloned.display_plain_text();
                        cloned.atomics.clear();
                    }
                    self.paragraphs.insert(insert_at, cloned);
                    insert_at += 1;
                }
            }
            self.cursor_p = first_inserted.min(self.paragraphs.len().saturating_sub(1));
            self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
            self.desired_col = self.cursor_c;
            self.mark_dirty();
            return;
        }

        // Charwise paste preserving inline styles!
        let text = self
            .yank_register
            .text
            .chars()
            .filter(|&c| c != ATOMIC_SENTINEL)
            .collect::<String>();
        if text.is_empty() {
            return;
        }
        let ins_at = if after {
            (self.cursor_c + 1).min(self.cur_len())
        } else {
            self.cursor_c
        };
        let char_styles = self.yank_register.char_styles.clone();
        let p = &mut self.paragraphs[self.cursor_p];
        let mut p_styles = p.char_styles();
        let mut pos = ins_at;
        for _ in 0..count {
            let delta = text.chars().count();
            insert_str_at(&mut p.text, pos, &text);
            p.shift_spans_on_insert(pos, delta);
            let add_styles: Vec<CharStyle> = if char_styles.len() == delta {
                char_styles.clone()
            } else {
                vec![CharStyle::default(); delta]
            };
            p_styles.splice(pos..pos, add_styles);
            pos += delta;
        }
        p.set_char_styles(&p_styles);
        self.cursor_c = pos.saturating_sub(1).min(self.cur_len().saturating_sub(1));
        self.desired_col = self.cursor_c;
        self.mark_dirty();
    }

    fn split_paragraph_content(&mut self, p_idx: usize, at_char: usize) -> EditableParagraph {
        let p = &mut self.paragraphs[p_idx];
        let full_styles = p.char_styles();
        let clamped = at_char.min(p.char_len());
        let right_text = split_string_at_char(&mut p.text, clamped);
        let left_styles = full_styles[..clamped].to_vec();
        let right_styles = full_styles[clamped..].to_vec();
        let mut right_atomics = Vec::new();
        p.atomics.retain(|a| {
            if a.char_pos >= clamped {
                let mut moved = a.clone();
                moved.char_pos -= clamped;
                right_atomics.push(moved);
                false
            } else {
                true
            }
        });
        p.set_char_styles(&left_styles);

        let mut tail = EditableParagraph::new_empty(String::new(), p.table_cell);
        tail.text = right_text;
        tail.atomics = right_atomics;
        tail.set_char_styles(&right_styles);
        tail
    }

    fn cur_len(&self) -> usize {
        self.paragraphs
            .get(self.cursor_p)
            .map(EditableParagraph::char_len)
            .unwrap_or(0)
    }

    fn clamp_cursor_col(&mut self) {
        let len = self.cur_len();
        if self.mode == DocEditorMode::Insert {
            self.cursor_c = self.cursor_c.min(len);
        } else {
            self.cursor_c = self.cursor_c.min(len.saturating_sub(1));
        }
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(UndoSnapshot {
            paragraphs: self.paragraphs.clone(),
            cursor_p: self.cursor_p,
            cursor_c: self.cursor_c,
        });
        if self.undo_stack.len() > 250 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(snap) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(UndoSnapshot {
            paragraphs: self.paragraphs.clone(),
            cursor_p: self.cursor_p,
            cursor_c: self.cursor_c,
        });
        self.paragraphs = snap.paragraphs;
        self.cursor_p = snap.cursor_p.min(self.paragraphs.len().saturating_sub(1));
        self.cursor_c = snap.cursor_c;
        self.clamp_cursor_col();
        self.desired_col = self.cursor_c;
        self.mark_dirty();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(snap) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(UndoSnapshot {
            paragraphs: self.paragraphs.clone(),
            cursor_p: self.cursor_p,
            cursor_c: self.cursor_c,
        });
        self.paragraphs = snap.paragraphs;
        self.cursor_p = snap.cursor_p.min(self.paragraphs.len().saturating_sub(1));
        self.cursor_c = snap.cursor_c;
        self.clamp_cursor_col();
        self.desired_col = self.cursor_c;
        self.mark_dirty();
        true
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
        self.edit_version = self.edit_version.wrapping_add(1);
        self.last_edit_at = Some(Instant::now());
    }
}

// ---------------------------------------------------------------------------
// Helpers: URL normalization, span-safe mutations, text-objects & motions
// ---------------------------------------------------------------------------

pub fn normalize_link_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") || trimmed.starts_with("mailto:") {
        Some(trimmed.to_string())
    } else {
        Some(format!("https://{trimmed}"))
    }
}

fn append_paragraph_tail(dst: &mut EditableParagraph, tail: EditableParagraph) {
    let offset = dst.char_len();
    let mut dst_styles = dst.char_styles();
    let tail_styles = tail.char_styles();
    dst.text.push_str(&tail.text);
    dst_styles.extend(tail_styles);
    dst.set_char_styles(&dst_styles);
    for mut a in tail.atomics {
        a.char_pos += offset;
        dst.atomics.push(a);
    }
}

fn remove_char_range_preserving_spans(p: &mut EditableParagraph, start: usize, end: usize) {
    let len = p.char_len();
    let s = start.min(len);
    let e = end.min(len);
    if e <= s {
        return;
    }
    let sb = char_to_byte(&p.text, s);
    let eb = char_to_byte(&p.text, e);
    p.text.replace_range(sb..eb, "");
    p.shift_spans_on_delete(s, e);
}

fn replace_char_range_preserving_spans(
    p: &mut EditableParagraph,
    start: usize,
    end: usize,
    replacement: &str,
) {
    let len = p.char_len();
    let s = start.min(len);
    let e = end.min(len);
    let sb = char_to_byte(&p.text, s);
    let eb = char_to_byte(&p.text, e);
    p.text.replace_range(sb..eb, replacement);
    if e > s {
        p.shift_spans_on_delete(s, e);
    }
    let ins_len = replacement.chars().count();
    if ins_len > 0 {
        p.shift_spans_on_insert(s, ins_len);
    }
}

fn toggle_case_range(s: &mut String, start: usize, end: usize) {
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.chars().enumerate() {
        if i >= start && i < end {
            if ch.is_uppercase() {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            } else if ch.is_lowercase() {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
            } else {
                out.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    *s = out;
}

fn transform_case_range(s: &mut String, start: usize, end: usize, upper: bool) {
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.chars().enumerate() {
        if i >= start && i < end {
            if upper {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
            } else {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        } else {
            out.push(ch);
        }
    }
    *s = out;
}

fn first_non_ws(s: &str) -> usize {
    s.chars().position(|c| !c.is_whitespace()).unwrap_or(0)
}

fn last_non_ws(s: &str) -> usize {
    let chars: Vec<char> = s.chars().collect();
    for i in (0..chars.len()).rev() {
        if !chars[i].is_whitespace() {
            return i;
        }
    }
    0
}

fn word_class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn next_word_start(s: &str, col: usize) -> usize {
    next_word_start_kind(s, col, false)
}

fn prev_word_start(s: &str, col: usize) -> usize {
    prev_word_start_kind(s, col, false)
}

fn next_word_start_kind(s: &str, col: usize, big: bool) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut i = col.min(chars.len() - 1);
    let kind = word_class(chars[i], big);
    if kind != 0 {
        while i < chars.len() && word_class(chars[i], big) == kind {
            i += 1;
        }
    }
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i.min(chars.len())
}

fn prev_word_start_kind(s: &str, col: usize, big: bool) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() || col == 0 {
        return 0;
    }
    let mut i = col.min(chars.len()).saturating_sub(1);
    while i > 0 && chars[i].is_whitespace() {
        i -= 1;
    }
    let kind = word_class(chars[i], big);
    while i > 0 && word_class(chars[i - 1], big) == kind {
        i -= 1;
    }
    i
}

fn next_word_end_kind(s: &str, col: usize, big: bool) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut i = (col + 1).min(chars.len() - 1);
    while i + 1 < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let kind = word_class(chars[i], big);
    while i + 1 < chars.len() && word_class(chars[i + 1], big) == kind {
        i += 1;
    }
    i
}

fn find_char_in_line(
    s: &str,
    col: usize,
    forward: bool,
    till: bool,
    target: char,
) -> Option<usize> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return None;
    }
    if forward {
        for (i, &ch) in chars.iter().enumerate().skip(col + 1) {
            if ch == target {
                return Some(if till { i.saturating_sub(1) } else { i });
            }
        }
    } else {
        for i in (0..col.min(chars.len())).rev() {
            if chars[i] == target {
                return Some(if till {
                    (i + 1).min(chars.len() - 1)
                } else {
                    i
                });
            }
        }
    }
    None
}

/// Resolve Vim text objects: `iw`/`aw`, `iW`/`aW`, `i"`/`a"`, `i'`/`a'`, ``i`/a` ``,
/// `i(`/`a(`/`)`/`b`, `i[`/`a[`/`]`, `i{`/`a{`/`}`/`B`, `i<`/`a<`/`>`.
pub fn resolve_text_object(s: &str, col: usize, obj: char, inner: bool) -> Option<(usize, usize)> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let pos = col.min(chars.len() - 1);

    if obj == 'w' || obj == 'W' {
        let big = obj == 'W';
        let target = word_class(chars[pos], big);
        let mut start = pos;
        while start > 0 && word_class(chars[start - 1], big) == target {
            start -= 1;
        }
        let mut end = pos + 1;
        while end < chars.len() && word_class(chars[end], big) == target {
            end += 1;
        }
        if !inner {
            let had_trailing_ws = end < chars.len() && chars[end].is_whitespace();
            if had_trailing_ws {
                while end < chars.len() && chars[end].is_whitespace() {
                    end += 1;
                }
            } else {
                while start > 0 && chars[start - 1].is_whitespace() {
                    start -= 1;
                }
            }
        }
        return Some((start, end));
    }

    let (open, close) = match obj {
        '"' => ('"', '"'),
        '\'' => ('\'', '\''),
        '`' => ('`', '`'),
        '(' | ')' | 'b' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        '{' | '}' | 'B' => ('{', '}'),
        '<' | '>' => ('<', '>'),
        _ => return None,
    };

    if open == close {
        let mut left = None;
        for i in (0..=pos).rev() {
            if chars[i] == open {
                left = Some(i);
                break;
            }
        }
        let left = left?;
        let right = (left + 1..chars.len()).find(|&i| chars[i] == close)?;
        if inner {
            Some((left + 1, right))
        } else {
            Some((left, right + 1))
        }
    } else {
        let mut depth = 0i32;
        let mut left = None;
        for i in (0..=pos).rev() {
            if chars[i] == close && i != pos {
                depth += 1;
            } else if chars[i] == open {
                if depth == 0 {
                    left = Some(i);
                    break;
                }
                depth -= 1;
            }
        }
        let left = left?;
        let mut depth = 0i32;
        let mut right = None;
        for (i, &ch) in chars.iter().enumerate().skip(left + 1) {
            if ch == open {
                depth += 1;
            } else if ch == close {
                if depth == 0 {
                    right = Some(i);
                    break;
                }
                depth -= 1;
            }
        }
        let right = right?;
        if inner {
            Some((left + 1, right))
        } else {
            Some((left, right + 1))
        }
    }
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn insert_str_at(s: &mut String, char_idx: usize, text: &str) {
    let b = char_to_byte(s, char_idx);
    s.insert_str(b, text);
}

fn split_string_at_char(s: &mut String, char_idx: usize) -> String {
    let b = char_to_byte(s, char_idx);
    s.split_off(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::ast::ParsedDocument;
    use crate::model::doc::GoogleDocument;

    fn sample_editor(text: &str) -> DocEditorState {
        let json = serde_json::json!({
            "documentId": "d1",
            "title": "Test",
            "body": {
                "content": [{
                    "startIndex": 1,
                    "endIndex": text.encode_utf16().count() + 2,
                    "paragraph": {
                        "elements": [{ "textRun": { "content": format!("{text}\n") } }]
                    }
                }]
            }
        });
        let raw: GoogleDocument = serde_json::from_value(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&raw);
        DocEditorState::from_tab(
            0,
            &parsed.tabs[0],
            0,
            0,
            DocEditorMode::Normal,
            HashMap::new(),
        )
    }

    #[test]
    fn esc_in_normal_stays_in_normal_and_m_exits_to_viewing() {
        let mut ed = sample_editor("hello world");
        assert_eq!(
            ed.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            DocEditorAction::None
        );
        assert_eq!(ed.mode, DocEditorMode::Normal);
        assert_eq!(
            ed.handle_key(KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT)),
            DocEditorAction::ToggleExitToViewing
        );
    }

    #[test]
    fn vim_counts_text_objects_and_burst_coalesced_insert_undo() {
        let mut ed = sample_editor(r#"Hello "world peace" (test) alpha beta gamma"#);
        ed.cursor_c = 8;
        for ch in ['d', 'i', '"'] {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(ed.paragraphs[0].text, r#"Hello "" (test) alpha beta gamma"#);
        assert!(ed.undo());
        assert_eq!(
            ed.paragraphs[0].text,
            r#"Hello "world peace" (test) alpha beta gamma"#
        );

        // Count + operator: `2dw` deletes 2 words!
        ed.cursor_c = 0;
        for ch in ['2', 'd', 'w'] {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(ed.paragraphs[0].text.starts_with("world"));

        // Burst-coalesced Insert undo: typing "abc" undoes in ONE `u`!
        let before = ed.paragraphs[0].text.clone();
        ed.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        for ch in ['a', 'b', 'c'] {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        ed.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(ed.paragraphs[0].text.starts_with("abc"));
        ed.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(ed.paragraphs[0].text, before);
    }

    #[test]
    fn inline_markdown_auto_triggers_and_single_undo_reverts_to_literal() {
        let mut ed = sample_editor("");
        ed.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        for ch in "**bold**".chars() {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(ed.paragraphs[0].text, "bold");
        assert!(ed.paragraphs[0].style_at(0).bold);
        assert!(!ed.active_style.bold); // No bleed!

        // One `u` reverts back to literal `**bold**`!
        ed.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        ed.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(ed.paragraphs[0].text, "**bold**");
    }

    #[test]
    fn atomic_chip_two_step_backspace_safety() {
        let json = serde_json::json!({
            "documentId": "d1",
            "title": "Chip",
            "body": {
                "content": [{
                    "startIndex": 1,
                    "endIndex": 7,
                    "paragraph": {
                        "elements": [
                            { "textRun": { "content": "Hi " } },
                            { "person": { "personProperties": { "name": "Alex", "email": "a@b.c" } } },
                            { "textRun": { "content": "!\n" } }
                        ]
                    }
                }]
            }
        });
        let raw: GoogleDocument = serde_json::from_value(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&raw);
        let mut ed = DocEditorState::from_tab(
            0,
            &parsed.tabs[0],
            0,
            4, // right after chip (index 3)
            DocEditorMode::Insert,
            HashMap::new(),
        );

        // 1st Backspace arms without deleting!
        let act1 = ed.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(matches!(act1, DocEditorAction::Toast(msg) if msg.contains("Backspace again")));
        assert_eq!(ed.paragraphs[0].atomics.len(), 1);
        assert_eq!(ed.armed_atomic_delete, Some((0, 3)));

        // 2nd Backspace deletes the 1-UTF-16-unit chip!
        ed.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(ed.paragraphs[0].atomics.is_empty());
        assert_eq!(ed.paragraphs[0].text, "Hi !");
    }

    #[test]
    fn inflight_flush_never_clobbers_live_typing() {
        let mut ed = sample_editor("Hello");
        let mut flush = DocFlushState::default();

        // User types " World" -> snapshot batch 1
        ed.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        for ch in " World".chars() {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let b1 = ed.take_flush_batch(flush.alloc_id(), false, false).unwrap();
        flush.enqueue(b1);
        let dispatched = flush.take_next_dispatch().unwrap();

        // While batch 1 is in flight, user keeps typing "!!!"
        for ch in "!!!".chars() {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(ed.paragraphs[0].text, "Hello World!!!");

        // Batch 1 completes with server snapshot "Hello World"
        let server_json = serde_json::json!({
            "documentId": "d1",
            "title": "Test",
            "body": {
                "content": [{
                    "startIndex": 1,
                    "endIndex": 13,
                    "paragraph": {
                        "elements": [{ "textRun": { "content": "Hello World\n" } }]
                    }
                }]
            }
        });
        let server_doc = ParsedDocument::from_google_doc(
            &serde_json::from_value::<GoogleDocument>(server_json).unwrap(),
        );
        let done = flush.complete_in_flight_ok().unwrap();
        assert_eq!(done.id, dispatched.id);
        ed.on_batch_saved(&done.target_paragraphs, Some(&server_doc.tabs[0]), false);

        // Live typing "!!!" MUST survive completely intact!
        assert_eq!(ed.paragraphs[0].text, "Hello World!!!");
        assert!(ed.dirty);

        // Next batch sends ONLY "!!!" at index 12!
        let b2 = ed.take_flush_batch(flush.alloc_id(), false, false).unwrap();
        assert_eq!(b2.requests[0]["insertText"]["location"]["index"], 12);
        assert_eq!(b2.requests[0]["insertText"]["text"], "!!!");
    }

    #[test]
    fn ctrl_b_is_page_up_in_normal_and_bold_toggle_in_insert() {
        let mut ed = sample_editor("hello");
        // Normal mode: Ctrl+B does NOT toggle bold
        ed.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(!ed.active_style.bold);
        assert!(ed.paragraphs[0].formats.is_empty());

        // Insert mode: Ctrl+B toggles active_style.bold WITHOUT leaving Insert!
        ed.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        ed.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(ed.mode, DocEditorMode::Insert);
        assert!(ed.active_style.bold);
    }
}
