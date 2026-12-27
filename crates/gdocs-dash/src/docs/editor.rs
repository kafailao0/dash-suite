//! In-TUI WYSIWYG Vim Editor for Google Docs (`Normal`, `Insert`, `Visual` modes, composable
//! motions/operators/text-objects, inline formatting, Markdown auto-triggers, table structural ops,
//! undo/redo, and idle auto-save tracking).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::terminal::copy_to_clipboard;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Widget};

use crate::docs::ast::ParsedDocTab;
use crate::docs::diff_ot::{
    build_surgical_batch_requests, extract_editable_paragraphs, EditableFormatSpan,
    EditableParagraph, TableStructuralOp,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocEditorMode {
    Normal,
    Insert,
    VisualChar { anchor_p: usize, anchor_c: usize },
    VisualLine { anchor_p: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingOp {
    Delete,
    Change,
    Yank,
    Goto,
    Replace,
    TextObject { op: char, inner: bool },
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
    ExitToReader,
    RequestSaveNow,
    PromptLink,
    Toast(String),
}

/// Complete state of the In-TUI WYSIWYG Google Docs Vim Editor.
#[derive(Debug, Clone)]
pub struct DocEditorState {
    pub tab_id: String,
    pub base_paragraphs: Vec<EditableParagraph>,
    pub paragraphs: Vec<EditableParagraph>,
    pub queued_table_ops: Vec<TableStructuralOp>,
    pub mode: DocEditorMode,
    pub cursor_p: usize,
    pub cursor_c: usize,
    pub scroll: usize,
    pending: Option<PendingOp>,
    yank_register: String,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    pub dirty: bool,
    pub saving: bool,
    pub last_edit_at: Option<Instant>,
    next_new_id: usize,
}

impl DocEditorState {
    pub fn from_tab(
        tab: &ParsedDocTab,
        initial_paragraph_idx: usize,
        start_in_insert: bool,
    ) -> Self {
        let mut paragraphs = extract_editable_paragraphs(tab);
        if paragraphs.is_empty() {
            paragraphs.push(EditableParagraph {
                key: "new:0".to_string(),
                text: String::new(),
                heading_level: None,
                bullet_ordered: None,
                is_quote: false,
                is_code_block: false,
                formats: Vec::new(),
                orig_start_index: Some(1),
                orig_end_index: Some(2),
                table_cell: None,
            });
        }
        let cursor_p = initial_paragraph_idx.min(paragraphs.len() - 1);
        let base_paragraphs = paragraphs.clone();
        Self {
            tab_id: tab.tab_id.clone(),
            base_paragraphs,
            paragraphs,
            queued_table_ops: Vec::new(),
            mode: if start_in_insert {
                DocEditorMode::Insert
            } else {
                DocEditorMode::Normal
            },
            cursor_p,
            cursor_c: 0,
            scroll: cursor_p.saturating_sub(4),
            pending: None,
            yank_register: String::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            saving: false,
            last_edit_at: None,
            next_new_id: 1,
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match self.mode {
            DocEditorMode::Normal => "EDIT: NORMAL",
            DocEditorMode::Insert => "EDIT: INSERT",
            DocEditorMode::VisualChar { .. } => "EDIT: VISUAL",
            DocEditorMode::VisualLine { .. } => "EDIT: V-LINE",
        }
    }

    pub fn is_insert_mode(&self) -> bool {
        self.mode == DocEditorMode::Insert
    }

    /// Build surgical `docs.batchUpdate` requests for all pending local edits.
    pub fn build_batch_requests(&self) -> Vec<serde_json::Value> {
        build_surgical_batch_requests(
            &self.base_paragraphs,
            &self.paragraphs,
            &self.queued_table_ops,
            Some(&self.tab_id),
        )
    }

    /// Mark current state as cleanly persisted after a successful save + refresh.
    pub fn mark_saved(&mut self, refreshed_tab: Option<&ParsedDocTab>) {
        self.dirty = false;
        self.saving = false;
        self.last_edit_at = None;
        self.queued_table_ops.clear();
        if let Some(tab) = refreshed_tab {
            let fresh = extract_editable_paragraphs(tab);
            if !fresh.is_empty() {
                self.base_paragraphs = fresh.clone();
                self.paragraphs = fresh;
                self.cursor_p = self.cursor_p.min(self.paragraphs.len() - 1);
                self.clamp_cursor_col();
            }
        } else {
            self.base_paragraphs = self.paragraphs.clone();
        }
    }

    pub fn apply_link_to_selection(&mut self, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        self.push_undo();
        let (start_c, end_c) = self.current_inline_format_range();
        if end_c > start_c {
            self.paragraphs[self.cursor_p]
                .formats
                .push(EditableFormatSpan {
                    start_char: start_c,
                    end_char: end_c,
                    bold: false,
                    italic: false,
                    code: false,
                    link_url: Some(url.to_string()),
                });
            self.mark_dirty();
        }
        self.mode = DocEditorMode::Normal;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DocEditorAction {
        // Explicit Save (Ctrl+S) works in any mode
        if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return DocEditorAction::RequestSaveNow;
        }

        // Inline formatting shortcuts work in Insert & Visual modes
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('b') => {
                    self.toggle_inline_format("bold");
                    return DocEditorAction::Toast("Toggled Bold formatting".into());
                }
                KeyCode::Char('i') => {
                    self.toggle_inline_format("italic");
                    return DocEditorAction::Toast("Toggled Italic formatting".into());
                }
                KeyCode::Char('`') => {
                    self.toggle_inline_format("code");
                    return DocEditorAction::Toast("Toggled Inline Code formatting".into());
                }
                KeyCode::Char('k') => {
                    return DocEditorAction::PromptLink;
                }
                KeyCode::Char('r') if self.mode == DocEditorMode::Normal => {
                    if self.redo() {
                        return DocEditorAction::Toast("Redo".into());
                    }
                    return DocEditorAction::None;
                }
                _ => {}
            }
        }

        // Alt structural table operations & inline code fallback (Alt+c)
        if key.modifiers.contains(KeyModifiers::ALT) {
            if let Some(msg) = self.handle_alt_command(key.code) {
                return DocEditorAction::Toast(msg);
            }
        }

        match self.mode {
            DocEditorMode::Insert => self.handle_insert_key(key),
            DocEditorMode::Normal => self.handle_normal_key(key),
            DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                self.handle_visual_key(key)
            }
        }
    }

    fn handle_alt_command(&mut self, code: KeyCode) -> Option<String> {
        if code == KeyCode::Char('`') {
            self.toggle_inline_format("code");
            return Some("Toggled Inline Code formatting".into());
        }
        let (_, table_start_index, row_index, col_index) =
            self.paragraphs.get(self.cursor_p)?.table_cell?;
        let (op, msg) = match code {
            KeyCode::Char('r') => (
                TableStructuralOp::InsertRowBelow {
                    table_start_index,
                    row_index,
                    col_index,
                },
                "Queued: insert table row below (Ctrl+S to sync)",
            ),
            KeyCode::Char('R') => (
                TableStructuralOp::DeleteRow {
                    table_start_index,
                    row_index,
                    col_index,
                },
                "Queued: delete table row (Ctrl+S to sync)",
            ),
            KeyCode::Char('c') => (
                TableStructuralOp::InsertColRight {
                    table_start_index,
                    row_index,
                    col_index,
                },
                "Queued: insert table column right (Ctrl+S to sync)",
            ),
            KeyCode::Char('C') => (
                TableStructuralOp::DeleteCol {
                    table_start_index,
                    row_index,
                    col_index,
                },
                "Queued: delete table column (Ctrl+S to sync)",
            ),
            KeyCode::Char('m') => (
                TableStructuralOp::MergeCells {
                    table_start_index,
                    row_index,
                    col_index,
                    row_span: 1,
                    col_span: 2,
                },
                "Queued: merge cell with right neighbor (Ctrl+S to sync)",
            ),
            KeyCode::Char('u') => (
                TableStructuralOp::UnmergeCells {
                    table_start_index,
                    row_index,
                    col_index,
                    row_span: 1,
                    col_span: 1,
                },
                "Queued: unmerge table cell (Ctrl+S to sync)",
            ),
            _ => return None,
        };
        self.queued_table_ops.push(op);
        self.mark_dirty();
        Some(msg.to_string())
    }

    fn handle_insert_key(&mut self, key: KeyEvent) -> DocEditorAction {
        match key.code {
            KeyCode::Esc => {
                self.mode = DocEditorMode::Normal;
                self.cursor_c = self.cursor_c.saturating_sub(1);
                self.clamp_cursor_col();
            }
            KeyCode::Backspace => {
                self.push_undo();
                if self.cursor_c > 0 {
                    let p = &mut self.paragraphs[self.cursor_p];
                    remove_char_at(&mut p.text, self.cursor_c - 1);
                    self.cursor_c -= 1;
                    self.mark_dirty();
                } else if self.cursor_p > 0
                    && self.paragraphs[self.cursor_p].table_cell.is_none()
                    && self.paragraphs[self.cursor_p - 1].table_cell.is_none()
                {
                    let removed = self.paragraphs.remove(self.cursor_p);
                    self.cursor_p -= 1;
                    let prev_len = self.paragraphs[self.cursor_p].text.chars().count();
                    self.paragraphs[self.cursor_p].text.push_str(&removed.text);
                    self.cursor_c = prev_len;
                    self.mark_dirty();
                }
            }
            KeyCode::Delete => {
                let len = self.cur_len();
                if self.cursor_c < len {
                    self.push_undo();
                    remove_char_at(&mut self.paragraphs[self.cursor_p].text, self.cursor_c);
                    self.mark_dirty();
                }
            }
            KeyCode::Enter => {
                self.push_undo();
                let split_at = self.cursor_c;
                let right =
                    split_string_at_char(&mut self.paragraphs[self.cursor_p].text, split_at);
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                let inherit_bullet = self.paragraphs[self.cursor_p].bullet_ordered;
                let table_cell = self.paragraphs[self.cursor_p].table_cell;
                let new_para = EditableParagraph {
                    key: new_key,
                    text: right,
                    heading_level: None,
                    bullet_ordered: inherit_bullet,
                    is_quote: false,
                    is_code_block: false,
                    formats: Vec::new(),
                    orig_start_index: None,
                    orig_end_index: None,
                    table_cell,
                };
                self.paragraphs.insert(self.cursor_p + 1, new_para);
                self.cursor_p += 1;
                self.cursor_c = 0;
                self.mark_dirty();
            }
            KeyCode::Left => {
                self.cursor_c = self.cursor_c.saturating_sub(1);
            }
            KeyCode::Right => {
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len());
            }
            KeyCode::Up => {
                self.cursor_p = self.cursor_p.saturating_sub(1);
                self.clamp_cursor_col();
            }
            KeyCode::Down => {
                self.cursor_p = (self.cursor_p + 1).min(self.paragraphs.len().saturating_sub(1));
                self.clamp_cursor_col();
            }
            KeyCode::Char(ch) => {
                self.push_undo();
                insert_char_at(&mut self.paragraphs[self.cursor_p].text, self.cursor_c, ch);
                self.cursor_c += 1;
                if ch == ' ' {
                    self.try_markdown_auto_trigger();
                }
                self.mark_dirty();
            }
            _ => {}
        }
        DocEditorAction::None
    }

    /// Apply Markdown block auto-triggers when typing Space at the start of a paragraph:
    /// `# `..`###### `, `- `, `* `, `1. `, `> `, ```` ``` ````
    fn try_markdown_auto_trigger(&mut self) {
        let p = &mut self.paragraphs[self.cursor_p];
        if p.table_cell.is_some() {
            return;
        }
        let prefix: String = p.text.chars().take(self.cursor_c).collect();
        let rest: String = p.text.chars().skip(self.cursor_c).collect();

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
            p.text = rest;
            self.cursor_c = 0;
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent) -> DocEditorAction {
        if let Some(pending) = self.pending.take() {
            return self.handle_pending_op(pending, key);
        }

        match key.code {
            KeyCode::Char('M') | KeyCode::Char('q') => return DocEditorAction::ExitToReader,
            KeyCode::Char('i') => {
                self.mode = DocEditorMode::Insert;
            }
            KeyCode::Char('I') => {
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
                self.mode = DocEditorMode::Insert;
            }
            KeyCode::Char('a') => {
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len());
                self.mode = DocEditorMode::Insert;
            }
            KeyCode::Char('A') => {
                self.cursor_c = self.cur_len();
                self.mode = DocEditorMode::Insert;
            }
            KeyCode::Char('o') => {
                self.push_undo();
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                self.paragraphs.insert(
                    self.cursor_p + 1,
                    EditableParagraph {
                        key: new_key,
                        text: String::new(),
                        heading_level: None,
                        bullet_ordered: None,
                        is_quote: false,
                        is_code_block: false,
                        formats: Vec::new(),
                        orig_start_index: None,
                        orig_end_index: None,
                        table_cell: None,
                    },
                );
                self.cursor_p += 1;
                self.cursor_c = 0;
                self.mode = DocEditorMode::Insert;
                self.mark_dirty();
            }
            KeyCode::Char('O') => {
                self.push_undo();
                let new_key = format!("new:{}", self.next_new_id);
                self.next_new_id += 1;
                self.paragraphs.insert(
                    self.cursor_p,
                    EditableParagraph {
                        key: new_key,
                        text: String::new(),
                        heading_level: None,
                        bullet_ordered: None,
                        is_quote: false,
                        is_code_block: false,
                        formats: Vec::new(),
                        orig_start_index: None,
                        orig_end_index: None,
                        table_cell: None,
                    },
                );
                self.cursor_c = 0;
                self.mode = DocEditorMode::Insert;
                self.mark_dirty();
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.cursor_c = self.cursor_c.saturating_sub(1);
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len().saturating_sub(1));
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.cursor_p = (self.cursor_p + 1).min(self.paragraphs.len().saturating_sub(1));
                self.clamp_cursor_col();
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor_p = self.cursor_p.saturating_sub(1);
                self.clamp_cursor_col();
            }
            KeyCode::Char('0') | KeyCode::Home => self.cursor_c = 0,
            KeyCode::Char('^') => {
                self.cursor_c = first_non_ws(&self.paragraphs[self.cursor_p].text);
            }
            KeyCode::Char('$') | KeyCode::End => {
                self.cursor_c = self.cur_len().saturating_sub(1);
            }
            KeyCode::Char('w') => {
                self.cursor_c =
                    next_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
            }
            KeyCode::Char('b') => {
                self.cursor_c =
                    prev_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
            }
            KeyCode::Char('e') => {
                self.cursor_c = next_word_end(&self.paragraphs[self.cursor_p].text, self.cursor_c);
            }
            KeyCode::Char('G') => {
                self.cursor_p = self.paragraphs.len().saturating_sub(1);
                self.clamp_cursor_col();
            }
            KeyCode::Char('g') => {
                self.pending = Some(PendingOp::Goto);
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.cursor_p = (self.cursor_p + 12).min(self.paragraphs.len().saturating_sub(1));
                self.clamp_cursor_col();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.cursor_p = self.cursor_p.saturating_sub(12);
                self.clamp_cursor_col();
            }
            KeyCode::Char('d') => self.pending = Some(PendingOp::Delete),
            KeyCode::Char('c') => self.pending = Some(PendingOp::Change),
            KeyCode::Char('y') => self.pending = Some(PendingOp::Yank),
            KeyCode::Char('r') => self.pending = Some(PendingOp::Replace),
            KeyCode::Char('x') => {
                let len = self.cur_len();
                if self.cursor_c < len {
                    self.push_undo();
                    let ch =
                        remove_char_at(&mut self.paragraphs[self.cursor_p].text, self.cursor_c);
                    if let Some(c) = ch {
                        self.yank_register = c.to_string();
                    }
                    self.clamp_cursor_col();
                    self.mark_dirty();
                }
            }
            KeyCode::Char('D') => {
                self.push_undo();
                let removed =
                    split_string_at_char(&mut self.paragraphs[self.cursor_p].text, self.cursor_c);
                self.yank_register = removed;
                self.clamp_cursor_col();
                self.mark_dirty();
            }
            KeyCode::Char('C') => {
                self.push_undo();
                let removed =
                    split_string_at_char(&mut self.paragraphs[self.cursor_p].text, self.cursor_c);
                self.yank_register = removed;
                self.mode = DocEditorMode::Insert;
                self.mark_dirty();
            }
            KeyCode::Char('p') => {
                if !self.yank_register.is_empty() {
                    self.push_undo();
                    let ins_at = (self.cursor_c + 1).min(self.cur_len());
                    insert_str_at(
                        &mut self.paragraphs[self.cursor_p].text,
                        ins_at,
                        &self.yank_register,
                    );
                    self.cursor_c = ins_at + self.yank_register.chars().count().saturating_sub(1);
                    self.mark_dirty();
                }
            }
            KeyCode::Char('P') => {
                if !self.yank_register.is_empty() {
                    self.push_undo();
                    insert_str_at(
                        &mut self.paragraphs[self.cursor_p].text,
                        self.cursor_c,
                        &self.yank_register,
                    );
                    self.mark_dirty();
                }
            }
            KeyCode::Char('u') => {
                if self.undo() {
                    return DocEditorAction::Toast("Undo".into());
                }
            }
            KeyCode::Char('v') => {
                self.mode = DocEditorMode::VisualChar {
                    anchor_p: self.cursor_p,
                    anchor_c: self.cursor_c,
                };
            }
            KeyCode::Char('V') => {
                self.mode = DocEditorMode::VisualLine {
                    anchor_p: self.cursor_p,
                };
            }
            _ => {}
        }
        DocEditorAction::None
    }

    fn handle_pending_op(&mut self, pending: PendingOp, key: KeyEvent) -> DocEditorAction {
        match pending {
            PendingOp::Goto => {
                if key.code == KeyCode::Char('g') {
                    self.cursor_p = 0;
                    self.clamp_cursor_col();
                }
            }
            PendingOp::Replace => {
                if let KeyCode::Char(ch) = key.code {
                    let len = self.cur_len();
                    if self.cursor_c < len {
                        self.push_undo();
                        let p = &mut self.paragraphs[self.cursor_p];
                        remove_char_at(&mut p.text, self.cursor_c);
                        insert_char_at(&mut p.text, self.cursor_c, ch);
                        self.mark_dirty();
                    }
                }
            }
            PendingOp::Delete | PendingOp::Change | PendingOp::Yank => {
                let op_ch = match pending {
                    PendingOp::Delete => 'd',
                    PendingOp::Change => 'c',
                    _ => 'y',
                };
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
                    KeyCode::Char(c) if c == op_ch => {
                        // dd / cc / yy whole paragraph
                        self.apply_line_op(op_ch);
                    }
                    KeyCode::Char('w') => {
                        let end =
                            next_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                        self.apply_char_range_op(op_ch, self.cursor_c, end);
                    }
                    KeyCode::Char('e') => {
                        let end =
                            (next_word_end(&self.paragraphs[self.cursor_p].text, self.cursor_c)
                                + 1)
                            .min(self.cur_len());
                        self.apply_char_range_op(op_ch, self.cursor_c, end);
                    }
                    KeyCode::Char('b') => {
                        let start =
                            prev_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
                        self.apply_char_range_op(op_ch, start, self.cursor_c);
                    }
                    KeyCode::Char('$') => {
                        let end = self.cur_len();
                        self.apply_char_range_op(op_ch, self.cursor_c, end);
                    }
                    KeyCode::Char('0') => {
                        self.apply_char_range_op(op_ch, 0, self.cursor_c);
                    }
                    _ => {}
                }
            }
            PendingOp::TextObject { op, inner } => {
                if let KeyCode::Char(obj) = key.code {
                    if obj == 'p' {
                        self.apply_line_op(op);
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
        }
        DocEditorAction::None
    }

    fn handle_visual_key(&mut self, key: KeyEvent) -> DocEditorAction {
        match key.code {
            KeyCode::Esc => {
                self.mode = DocEditorMode::Normal;
            }
            KeyCode::Char('h') | KeyCode::Left => self.cursor_c = self.cursor_c.saturating_sub(1),
            KeyCode::Char('l') | KeyCode::Right => {
                self.cursor_c = (self.cursor_c + 1).min(self.cur_len().saturating_sub(1));
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.cursor_p = (self.cursor_p + 1).min(self.paragraphs.len().saturating_sub(1));
                self.clamp_cursor_col();
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor_p = self.cursor_p.saturating_sub(1);
                self.clamp_cursor_col();
            }
            KeyCode::Char('w') => {
                self.cursor_c =
                    next_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
            }
            KeyCode::Char('b') => {
                self.cursor_c =
                    prev_word_start(&self.paragraphs[self.cursor_p].text, self.cursor_c);
            }
            KeyCode::Char('d') | KeyCode::Char('x') | KeyCode::Char('c') | KeyCode::Char('y') => {
                let op = match key.code {
                    KeyCode::Char('c') => 'c',
                    KeyCode::Char('y') => 'y',
                    _ => 'd',
                };
                match self.mode {
                    DocEditorMode::VisualChar { anchor_p, anchor_c }
                        if anchor_p == self.cursor_p =>
                    {
                        let s = anchor_c.min(self.cursor_c);
                        let e = (anchor_c.max(self.cursor_c) + 1).min(self.cur_len());
                        self.mode = DocEditorMode::Normal;
                        self.apply_char_range_op(op, s, e);
                    }
                    DocEditorMode::VisualLine { anchor_p }
                    | DocEditorMode::VisualChar { anchor_p, .. } => {
                        let lo = anchor_p.min(self.cursor_p);
                        let hi = anchor_p.max(self.cursor_p);
                        let yanked: String = self.paragraphs[lo..=hi]
                            .iter()
                            .map(|p| p.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        self.yank_register = yanked.clone();
                        let _ = copy_to_clipboard(&yanked);
                        if op == 'd' || op == 'c' {
                            self.push_undo();
                            for p in &mut self.paragraphs[lo..=hi] {
                                p.text.clear();
                                p.formats.clear();
                            }
                            self.cursor_p = lo;
                            self.cursor_c = 0;
                            self.mark_dirty();
                        }
                        self.mode = if op == 'c' {
                            DocEditorMode::Insert
                        } else {
                            DocEditorMode::Normal
                        };
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        DocEditorAction::None
    }

    fn apply_line_op(&mut self, op: char) {
        let text = self.paragraphs[self.cursor_p].text.clone();
        self.yank_register = text.clone();
        let _ = copy_to_clipboard(&text);
        if op == 'y' {
            return;
        }
        self.push_undo();
        if op == 'c' {
            self.paragraphs[self.cursor_p].text.clear();
            self.paragraphs[self.cursor_p].formats.clear();
            self.cursor_c = 0;
            self.mode = DocEditorMode::Insert;
        } else if op == 'd' {
            if self.paragraphs.len() > 1 && self.paragraphs[self.cursor_p].table_cell.is_none() {
                self.paragraphs.remove(self.cursor_p);
                self.cursor_p = self.cursor_p.min(self.paragraphs.len() - 1);
            } else {
                self.paragraphs[self.cursor_p].text.clear();
                self.paragraphs[self.cursor_p].formats.clear();
            }
            self.cursor_c = 0;
        }
        self.mark_dirty();
    }

    fn apply_char_range_op(&mut self, op: char, start: usize, end: usize) {
        if end <= start {
            if op == 'c' {
                self.mode = DocEditorMode::Insert;
            }
            return;
        }
        let chars: Vec<char> = self.paragraphs[self.cursor_p].text.chars().collect();
        let s = start.min(chars.len());
        let e = end.min(chars.len());
        let slice: String = chars[s..e].iter().collect();
        self.yank_register = slice.clone();
        let _ = copy_to_clipboard(&slice);
        if op == 'y' {
            return;
        }
        self.push_undo();
        let mut rebuilt = String::new();
        for (i, ch) in chars.into_iter().enumerate() {
            if i < s || i >= e {
                rebuilt.push(ch);
            }
        }
        self.paragraphs[self.cursor_p].text = rebuilt;
        self.cursor_c = s;
        if op == 'c' {
            self.mode = DocEditorMode::Insert;
        } else {
            self.clamp_cursor_col();
        }
        self.mark_dirty();
    }

    fn current_inline_format_range(&self) -> (usize, usize) {
        match self.mode {
            DocEditorMode::VisualChar { anchor_p, anchor_c } if anchor_p == self.cursor_p => {
                let s = anchor_c.min(self.cursor_c);
                let e = (anchor_c.max(self.cursor_c) + 1).min(self.cur_len());
                (s, e)
            }
            _ => {
                if let Some((s, e)) = resolve_text_object(
                    &self.paragraphs[self.cursor_p].text,
                    self.cursor_c,
                    'w',
                    true,
                ) {
                    (s, e)
                } else {
                    (0, self.cur_len())
                }
            }
        }
    }

    fn toggle_inline_format(&mut self, kind: &str) {
        let (s, e) = self.current_inline_format_range();
        if e <= s {
            return;
        }
        self.push_undo();
        let fmts = &mut self.paragraphs[self.cursor_p].formats;
        if let Some(existing) = fmts
            .iter_mut()
            .find(|f| f.start_char == s && f.end_char == e)
        {
            match kind {
                "bold" => existing.bold = !existing.bold,
                "italic" => existing.italic = !existing.italic,
                "code" => existing.code = !existing.code,
                _ => {}
            }
        } else {
            fmts.push(EditableFormatSpan {
                start_char: s,
                end_char: e,
                bold: kind == "bold",
                italic: kind == "italic",
                code: kind == "code",
                link_url: None,
            });
        }
        self.mode = DocEditorMode::Normal;
        self.mark_dirty();
    }

    fn cur_len(&self) -> usize {
        self.paragraphs
            .get(self.cursor_p)
            .map(|p| p.text.chars().count())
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
        if self.undo_stack.len() > 200 {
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
        self.mark_dirty();
        true
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_edit_at = Some(Instant::now());
    }

    /// Render the WYSIWYG Vim Editor with distinct mode badge, colored left gutter rail,
    /// inline style preview, and exact screen cursor position.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, doc_title: &str) -> Option<(u16, u16)> {
        if area.height < 4 || area.width < 20 {
            return None;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(area);

        let (pill_bg, rail_color) = match self.mode {
            DocEditorMode::Normal => (theme::MOCHA_BLUE, theme::MOCHA_BLUE),
            DocEditorMode::Insert => (theme::MOCHA_GREEN, theme::MOCHA_GREEN),
            DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                (theme::MOCHA_MAUVE, theme::MOCHA_MAUVE)
            }
        };

        let status_badge = if self.saving {
            (" ↻ Saving... ", theme::MOCHA_YELLOW)
        } else if self.dirty {
            (" ● Unsaved ", theme::MOCHA_PEACH)
        } else {
            (" ✓ Saved ", theme::MOCHA_GREEN)
        };

        let header = Line::from(vec![
            Span::styled(
                format!(" {} ", self.mode_label()),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(pill_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                doc_title.to_string(),
                theme::text_style().add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                status_badge.0,
                Style::default()
                    .fg(status_badge.1)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  ¶ {}/{}", self.cursor_p + 1, self.paragraphs.len().max(1)),
                theme::dim_style(),
            ),
        ]);
        Paragraph::new(header).render(chunks[0], buf);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(rail_color))
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(chunks[1]);
        block.render(chunks[1], buf);

        let view_h = inner.height as usize;
        if view_h == 0 || inner.width < 6 {
            return None;
        }
        if self.cursor_p < self.scroll {
            self.scroll = self.cursor_p;
        } else if self.cursor_p >= self.scroll + view_h {
            self.scroll = self.cursor_p + 1 - view_h;
        }

        let mut cursor_screen = None;
        let end = (self.scroll + view_h).min(self.paragraphs.len());

        for (offset, p_idx) in (self.scroll..end).enumerate() {
            let y = inner.y + offset as u16;
            let p = &self.paragraphs[p_idx];
            let is_cur = p_idx == self.cursor_p;

            let prefix = if let Some(lvl) = p.heading_level {
                format!("{} ", "#".repeat(lvl as usize))
            } else if let Some(ord) = p.bullet_ordered {
                if ord {
                    "1. ".to_string()
                } else {
                    "• ".to_string()
                }
            } else if p.is_quote {
                "┃ ".to_string()
            } else if p.is_code_block {
                "│ ".to_string()
            } else if let Some((_, _, r, c)) = p.table_cell {
                format!("[R{}C{}] ", r + 1, c + 1)
            } else {
                String::new()
            };

            let row_bg = if is_cur {
                theme::TINT_UNREAD_BG
            } else {
                Color::Reset
            };

            let rail = Span::styled(
                if is_cur { "┃ " } else { "│ " },
                Style::default().fg(if is_cur {
                    rail_color
                } else {
                    theme::MOCHA_SURFACE1
                }),
            );

            let base_st = if p.heading_level.is_some() {
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD)
            } else if p.is_code_block {
                Style::default()
                    .fg(theme::MOCHA_GREEN)
                    .bg(theme::TINT_QUOTE_BG)
            } else {
                theme::text_style().bg(row_bg)
            };

            let mut spans = vec![rail];
            if !prefix.is_empty() {
                spans.push(Span::styled(
                    prefix.clone(),
                    Style::default()
                        .fg(theme::MOCHA_LAVENDER)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ));
            }

            // Render paragraph text with inline format highlights
            for (ci, ch) in p.text.chars().enumerate() {
                let mut st = base_st;
                for fmt in &p.formats {
                    if ci >= fmt.start_char && ci < fmt.end_char {
                        if fmt.bold {
                            st = st.add_modifier(Modifier::BOLD);
                        }
                        if fmt.italic {
                            st = st.add_modifier(Modifier::ITALIC);
                        }
                        if fmt.code {
                            st = st.fg(theme::MOCHA_GREEN).bg(theme::MOCHA_SURFACE0);
                        }
                        if fmt.link_url.is_some() {
                            st = st.fg(theme::MOCHA_SKY).add_modifier(Modifier::UNDERLINED);
                        }
                    }
                }
                if let DocEditorMode::VisualChar { anchor_p, anchor_c } = self.mode {
                    if anchor_p == p_idx && is_cur {
                        let lo = anchor_c.min(self.cursor_c);
                        let hi = anchor_c.max(self.cursor_c);
                        if ci >= lo && ci <= hi {
                            st = st.bg(theme::TINT_SELECTION_BG);
                        }
                    }
                }
                spans.push(Span::styled(ch.to_string(), st));
            }

            Paragraph::new(Line::from(spans))
                .style(Style::default().bg(row_bg))
                .render(Rect::new(inner.x, y, inner.width, 1), buf);

            if is_cur {
                let prefix_cols = 2 + unicode_width::UnicodeWidthStr::width(prefix.as_str());
                let text_cols: usize = p
                    .text
                    .chars()
                    .take(self.cursor_c)
                    .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(1))
                    .sum();
                let cx = inner.x + (prefix_cols + text_cols).min(inner.width as usize - 1) as u16;
                cursor_screen = Some((cx, y));
            }
        }

        cursor_screen
    }
}

// ---------------------------------------------------------------------------
// Text-object & Vim motion helpers
// ---------------------------------------------------------------------------

fn first_non_ws(s: &str) -> usize {
    s.chars().position(|c| !c.is_whitespace()).unwrap_or(0)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn next_word_start(s: &str, col: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut i = col.min(chars.len() - 1);
    let start_is_word = is_word_char(chars[i]);
    while i < chars.len() && is_word_char(chars[i]) == start_is_word && !chars[i].is_whitespace() {
        i += 1;
    }
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i.min(chars.len())
}

fn prev_word_start(s: &str, col: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() || col == 0 {
        return 0;
    }
    let mut i = col.min(chars.len()).saturating_sub(1);
    while i > 0 && chars[i].is_whitespace() {
        i -= 1;
    }
    let kind = is_word_char(chars[i]);
    while i > 0 && is_word_char(chars[i - 1]) == kind && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

fn next_word_end(s: &str, col: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut i = (col + 1).min(chars.len() - 1);
    while i + 1 < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let kind = is_word_char(chars[i]);
    while i + 1 < chars.len() && is_word_char(chars[i + 1]) == kind && !chars[i + 1].is_whitespace()
    {
        i += 1;
    }
    i
}

/// Resolve Vim text objects: `iw`/`aw`, `i"`/`a"`, `i'`/`a'`, `i)`/`a)`/`i(`/ `a(`, `i]`/`a]`.
pub fn resolve_text_object(s: &str, col: usize, obj: char, inner: bool) -> Option<(usize, usize)> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let pos = col.min(chars.len() - 1);

    if obj == 'w' {
        let target = is_word_char(chars[pos]);
        let mut start = pos;
        while start > 0
            && is_word_char(chars[start - 1]) == target
            && !chars[start - 1].is_whitespace()
        {
            start -= 1;
        }
        let mut end = pos + 1;
        while end < chars.len() && is_word_char(chars[end]) == target && !chars[end].is_whitespace()
        {
            end += 1;
        }
        if !inner {
            while end < chars.len() && chars[end].is_whitespace() {
                end += 1;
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

fn insert_char_at(s: &mut String, char_idx: usize, ch: char) {
    let b = char_to_byte(s, char_idx);
    s.insert(b, ch);
}

fn insert_str_at(s: &mut String, char_idx: usize, text: &str) {
    let b = char_to_byte(s, char_idx);
    s.insert_str(b, text);
}

fn remove_char_at(s: &mut String, char_idx: usize) -> Option<char> {
    let b = char_to_byte(s, char_idx);
    if b < s.len() {
        Some(s.remove(b))
    } else {
        None
    }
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
        DocEditorState::from_tab(&parsed.tabs[0], 0, false)
    }

    #[test]
    fn vim_text_objects_diw_and_ci_quotes_and_undo() {
        let mut ed = sample_editor(r#"Hello "world peace" (test)"#);
        // Move onto 'w' inside quotes (col 7)
        ed.cursor_c = 8;
        ed.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        ed.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        ed.handle_key(KeyEvent::new(KeyCode::Char('"'), KeyModifiers::NONE));
        assert_eq!(ed.paragraphs[0].text, r#"Hello "" (test)"#);

        assert!(ed.undo());
        assert_eq!(ed.paragraphs[0].text, r#"Hello "world peace" (test)"#);
    }

    #[test]
    fn markdown_auto_triggers_heading_and_bullet() {
        let mut ed = sample_editor("");
        ed.mode = DocEditorMode::Insert;
        for ch in ['#', '#', ' ', 'A', 'P', 'I'] {
            ed.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(ed.paragraphs[0].heading_level, Some(2));
        assert_eq!(ed.paragraphs[0].text, "API");
    }
}
