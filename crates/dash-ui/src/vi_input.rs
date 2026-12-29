//! Reusable single-line and multi-line Vi-modal text input widget.

use std::io::{self, Write};

use crossterm::cursor::SetCursorStyle;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::queue;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthChar;

use crate::theme;

/// Current editing mode of a [`ViInput`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViMode {
    #[default]
    Normal,
    Insert,
}

/// Result of handling a [`KeyEvent`] in [`ViInput`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViAction {
    /// Key was consumed by the editor.
    Handled,
    /// Key was not handled by the editor.
    Ignored,
    /// Single-line input received Enter in Insert (or Normal) mode.
    Submit,
    /// Esc was pressed while already in Normal mode (with no pending operator).
    Escape,
}

/// A visual wrapped row mapped back to logical line and character offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedLine {
    /// Logical line index in `ViInput::lines`.
    pub line_idx: usize,
    /// Starting character index (inclusive) within the logical line.
    pub char_start: usize,
    /// Ending character index (exclusive) within the logical line.
    pub char_end: usize,
    /// Rendered text slice for this visual row.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    lines: Vec<String>,
    row: usize,
    col: usize,
}

/// Return the desired terminal cursor style for a [`ViMode`]:
/// blinking bar in Insert mode, steady block in Normal mode.
pub const fn cursor_shape_for_mode(mode: ViMode) -> SetCursorStyle {
    match mode {
        ViMode::Insert => SetCursorStyle::BlinkingBar,
        ViMode::Normal => SetCursorStyle::SteadyBlock,
    }
}

/// Emit the terminal cursor shape sequence for `mode` via crossterm.
pub fn emit_cursor_shape<W: Write>(writer: &mut W, mode: ViMode) -> io::Result<()> {
    queue!(writer, cursor_shape_for_mode(mode))?;
    writer.flush()
}

/// Reusable Vi-modal text editor widget supporting both single-line and multi-line editing.
#[derive(Debug, Clone)]
pub struct ViInput {
    lines: Vec<String>,
    row: usize,
    col: usize,
    mode: ViMode,
    multiline: bool,
    pending_op: Option<char>,
    yank_buffer: String,
    yank_linewise: bool,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    scroll_y: usize,
    placeholder: String,
    text_style: Style,
    placeholder_style: Style,
}

impl Default for ViInput {
    fn default() -> Self {
        Self::single_line()
    }
}

impl ViInput {
    /// Create a single-line `ViInput` starting in Insert mode.
    pub fn single_line() -> Self {
        Self::new(false, ViMode::Insert)
    }

    /// Create a multi-line `ViInput` starting in Normal mode.
    pub fn multiline() -> Self {
        Self::new(true, ViMode::Normal)
    }

    /// Create a `ViInput` with explicit multiline flag and initial mode.
    pub fn new(multiline: bool, initial_mode: ViMode) -> Self {
        Self {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            mode: initial_mode,
            multiline,
            pending_op: None,
            yank_buffer: String::new(),
            yank_linewise: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            scroll_y: 0,
            placeholder: String::new(),
            text_style: theme::text_style(),
            placeholder_style: theme::dim_style(),
        }
    }

    /// Set placeholder text shown when the buffer is empty.
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Set the text rendering style.
    pub fn with_style(mut self, style: Style) -> Self {
        self.text_style = style;
        self
    }

    /// Current editing mode.
    pub fn mode(&self) -> ViMode {
        self.mode
    }

    /// Switch editing mode and clamp cursor appropriately.
    pub fn set_mode(&mut self, mode: ViMode) {
        self.mode = mode;
        self.pending_op = None;
        self.clamp_cursor();
    }

    /// Desired terminal cursor shape for the current mode.
    pub fn desired_cursor_shape(&self) -> SetCursorStyle {
        cursor_shape_for_mode(self.mode)
    }

    /// Emit the desired cursor shape to `writer`.
    pub fn emit_cursor_shape<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        emit_cursor_shape(writer, self.mode)
    }

    /// Current logical cursor position `(row, col)` in character indices.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    /// Move cursor to `(row, col)` clamped to valid buffer bounds.
    pub fn set_cursor(&mut self, row: usize, col: usize) {
        self.row = row.min(self.lines.len().saturating_sub(1));
        self.col = col;
        self.clamp_cursor();
    }

    /// Whether the buffer contains no text.
    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    /// Full text content joined by `\n`.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Replace buffer content and reset cursor to `(0, 0)`.
    pub fn set_text(&mut self, text: &str) {
        if self.multiline {
            let mut lines: Vec<String> = text.split('\n').map(ToOwned::to_owned).collect();
            if lines.is_empty() {
                lines.push(String::new());
            }
            self.lines = lines;
        } else {
            let single = text.replace(['\r', '\n'], " ");
            self.lines = vec![single];
        }
        self.row = 0;
        self.col = 0;
        self.scroll_y = 0;
        self.pending_op = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Clear all text and history.
    pub fn clear(&mut self) {
        self.set_text("");
    }

    /// Replace buffer content while pushing the previous content onto the undo stack
    /// so a single `u` in Normal mode restores the prior text cleanly.
    pub fn replace_text_preserving_undo(&mut self, text: &str) {
        self.push_undo();
        if self.multiline {
            let mut lines: Vec<String> = text.split('\n').map(ToOwned::to_owned).collect();
            if lines.is_empty() {
                lines.push(String::new());
            }
            self.lines = lines;
        } else {
            let single = text.replace(['\r', '\n'], " ");
            self.lines = vec![single];
        }
        self.row = 0;
        self.col = 0;
        self.scroll_y = 0;
        self.pending_op = None;
        self.clamp_cursor();
    }

    /// Access underlying logical lines.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Insert a pasted string at the current cursor position and advance the cursor.
    ///
    /// Pushes an undo snapshot before modifying the buffer.
    /// - For single-line inputs, normalizes `\r\n`, `\r`, and `\n` to a single line
    ///   (trimming trailing line breaks and replacing internal breaks with spaces) without
    ///   triggering a submit.
    /// - For multi-line inputs, normalizes `\r\n` and `\r` to `\n` and splits/inserts lines
    ///   at the cursor position.
    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");

        if !self.multiline {
            let single = normalized.trim_end_matches('\n').replace('\n', " ");
            if single.is_empty() {
                return;
            }
            self.push_undo();
            let byte_idx = char_to_byte_idx(&self.lines[self.row], self.col);
            self.lines[self.row].insert_str(byte_idx, &single);
            self.col += char_len(&single);
            self.clamp_cursor();
            return;
        }

        self.push_undo();
        let mut parts = normalized.split('\n');
        let first = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();

        let byte_idx = char_to_byte_idx(&self.lines[self.row], self.col);
        if rest.is_empty() {
            self.lines[self.row].insert_str(byte_idx, first);
            self.col += char_len(first);
        } else {
            let tail = self.lines[self.row].split_off(byte_idx);
            self.lines[self.row].push_str(first);
            let last_idx = rest.len() - 1;
            for (i, segment) in rest.into_iter().enumerate() {
                self.row += 1;
                if i == last_idx {
                    let mut final_line = String::with_capacity(segment.len() + tail.len());
                    final_line.push_str(segment);
                    final_line.push_str(&tail);
                    self.lines.insert(self.row, final_line);
                    self.col = char_len(segment);
                } else {
                    self.lines.insert(self.row, segment.to_string());
                }
            }
        }
        self.clamp_cursor();
    }

    /// Handle a crossterm [`KeyEvent`].
    pub fn handle_key(&mut self, key: KeyEvent) -> ViAction {
        if crate::terminal::is_submit_key(key) {
            return ViAction::Submit;
        }
        match self.mode {
            ViMode::Normal => self.handle_normal_key(key),
            ViMode::Insert => self.handle_insert_key(key),
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent) -> ViAction {
        // Ctrl-r: redo
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('r')) {
            self.pending_op = None;
            self.redo();
            return ViAction::Handled;
        }

        // Handle pending two-key sequences: gg, dd, dw, yy
        if let Some(op) = self.pending_op.take() {
            match (op, key.code) {
                ('g', KeyCode::Char('g')) => {
                    self.row = 0;
                    self.col = 0;
                    self.clamp_cursor();
                    return ViAction::Handled;
                }
                ('d', KeyCode::Char('d')) => {
                    self.delete_line();
                    return ViAction::Handled;
                }
                ('d', KeyCode::Char('w')) => {
                    self.delete_word();
                    return ViAction::Handled;
                }
                ('y', KeyCode::Char('y')) => {
                    self.yank_line();
                    return ViAction::Handled;
                }
                (_, KeyCode::Esc) => return ViAction::Handled,
                _ => {
                    // Cancel unknown sequence
                    return ViAction::Handled;
                }
            }
        }

        match key.code {
            KeyCode::Esc => ViAction::Escape,
            KeyCode::Enter if !self.multiline => ViAction::Submit,
            KeyCode::Char('h') | KeyCode::Left => {
                self.col = self.col.saturating_sub(1);
                ViAction::Handled
            }
            KeyCode::Char('l') | KeyCode::Right => {
                let max_col = self.max_normal_col(self.row);
                if self.col < max_col {
                    self.col += 1;
                }
                ViAction::Handled
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.clamp_cursor();
                }
                ViAction::Handled
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.row > 0 {
                    self.row -= 1;
                    self.clamp_cursor();
                }
                ViAction::Handled
            }
            KeyCode::Char('0') | KeyCode::Home => {
                self.col = 0;
                ViAction::Handled
            }
            KeyCode::Char('^') => {
                self.col = first_non_whitespace_col(&self.lines[self.row]);
                self.clamp_cursor();
                ViAction::Handled
            }
            KeyCode::Char('$') | KeyCode::End => {
                self.col = self.max_normal_col(self.row);
                ViAction::Handled
            }
            KeyCode::Char('w') => {
                self.move_word_forward();
                ViAction::Handled
            }
            KeyCode::Char('b') => {
                self.move_word_backward();
                ViAction::Handled
            }
            KeyCode::Char('e') => {
                self.move_word_end();
                ViAction::Handled
            }
            KeyCode::Char('G') => {
                self.row = self.lines.len().saturating_sub(1);
                self.col = 0;
                self.clamp_cursor();
                ViAction::Handled
            }
            KeyCode::Char('g') => {
                self.pending_op = Some('g');
                ViAction::Handled
            }
            KeyCode::Char('d') => {
                self.pending_op = Some('d');
                ViAction::Handled
            }
            KeyCode::Char('y') => {
                self.pending_op = Some('y');
                ViAction::Handled
            }
            KeyCode::Char('x') => {
                self.delete_char_under_cursor();
                ViAction::Handled
            }
            KeyCode::Char('p') => {
                self.paste(true);
                ViAction::Handled
            }
            KeyCode::Char('P') => {
                self.paste(false);
                ViAction::Handled
            }
            KeyCode::Char('u') => {
                self.undo();
                ViAction::Handled
            }
            KeyCode::Char('i') => {
                self.push_undo();
                self.mode = ViMode::Insert;
                ViAction::Handled
            }
            KeyCode::Char('I') => {
                self.push_undo();
                self.col = first_non_whitespace_col(&self.lines[self.row]);
                self.mode = ViMode::Insert;
                ViAction::Handled
            }
            KeyCode::Char('a') => {
                self.push_undo();
                let len = char_len(&self.lines[self.row]);
                if self.col < len {
                    self.col += 1;
                }
                self.mode = ViMode::Insert;
                ViAction::Handled
            }
            KeyCode::Char('A') => {
                self.push_undo();
                self.col = char_len(&self.lines[self.row]);
                self.mode = ViMode::Insert;
                ViAction::Handled
            }
            KeyCode::Char('o') if self.multiline => {
                self.push_undo();
                self.row += 1;
                self.lines.insert(self.row, String::new());
                self.col = 0;
                self.mode = ViMode::Insert;
                ViAction::Handled
            }
            KeyCode::Char('O') if self.multiline => {
                self.push_undo();
                self.lines.insert(self.row, String::new());
                self.col = 0;
                self.mode = ViMode::Insert;
                ViAction::Handled
            }
            _ => ViAction::Ignored,
        }
    }

    fn handle_insert_key(&mut self, key: KeyEvent) -> ViAction {
        match key.code {
            KeyCode::Esc => {
                self.mode = ViMode::Normal;
                if self.col > 0 {
                    self.col -= 1;
                }
                self.clamp_cursor();
                ViAction::Handled
            }
            KeyCode::Enter => {
                if !self.multiline {
                    return ViAction::Submit;
                }
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let alt = key.modifiers.contains(KeyModifiers::ALT);
                if ctrl || alt {
                    return ViAction::Ignored;
                }
                self.push_undo();
                let byte_idx = char_to_byte_idx(&self.lines[self.row], self.col);
                let tail = self.lines[self.row].split_off(byte_idx);
                self.row += 1;
                self.lines.insert(self.row, tail);
                self.col = 0;
                ViAction::Handled
            }
            KeyCode::Backspace => {
                if self.col > 0 {
                    let start = char_to_byte_idx(&self.lines[self.row], self.col - 1);
                    let end = char_to_byte_idx(&self.lines[self.row], self.col);
                    self.lines[self.row].replace_range(start..end, "");
                    self.col -= 1;
                } else if self.multiline && self.row > 0 {
                    let current = self.lines.remove(self.row);
                    self.row -= 1;
                    self.col = char_len(&self.lines[self.row]);
                    self.lines[self.row].push_str(&current);
                }
                ViAction::Handled
            }
            KeyCode::Delete => {
                let len = char_len(&self.lines[self.row]);
                if self.col < len {
                    let start = char_to_byte_idx(&self.lines[self.row], self.col);
                    let end = char_to_byte_idx(&self.lines[self.row], self.col + 1);
                    self.lines[self.row].replace_range(start..end, "");
                } else if self.multiline && self.row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row].push_str(&next);
                }
                ViAction::Handled
            }
            KeyCode::Left => {
                if self.col > 0 {
                    self.col -= 1;
                } else if self.multiline && self.row > 0 {
                    self.row -= 1;
                    self.col = char_len(&self.lines[self.row]);
                }
                ViAction::Handled
            }
            KeyCode::Right => {
                let len = char_len(&self.lines[self.row]);
                if self.col < len {
                    self.col += 1;
                } else if self.multiline && self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.col = 0;
                }
                ViAction::Handled
            }
            KeyCode::Up => {
                if self.row > 0 {
                    self.row -= 1;
                    self.clamp_cursor();
                }
                ViAction::Handled
            }
            KeyCode::Down => {
                if self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.clamp_cursor();
                }
                ViAction::Handled
            }
            KeyCode::Home => {
                self.col = 0;
                ViAction::Handled
            }
            KeyCode::End => {
                self.col = char_len(&self.lines[self.row]);
                ViAction::Handled
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.col > 0 {
                    let chars: Vec<char> = self.lines[self.row].chars().collect();
                    let mut start = self.col.min(chars.len());
                    while start > 0 && chars[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    while start > 0 && !chars[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    if start < self.col {
                        self.push_undo();
                        let b_start = char_to_byte_idx(&self.lines[self.row], start);
                        let b_end = char_to_byte_idx(&self.lines[self.row], self.col);
                        self.lines[self.row].replace_range(b_start..b_end, "");
                        self.col = start;
                    }
                }
                ViAction::Handled
            }
            KeyCode::Char(ch) => {
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    || key.modifiers.contains(KeyModifiers::ALT)
                {
                    return ViAction::Ignored;
                }
                let byte_idx = char_to_byte_idx(&self.lines[self.row], self.col);
                self.lines[self.row].insert(byte_idx, ch);
                self.col += 1;
                ViAction::Handled
            }
            _ => ViAction::Ignored,
        }
    }

    // -----------------------------------------------------------------------
    // Editing operations & undo/redo
    // -----------------------------------------------------------------------

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        }
    }

    fn push_undo(&mut self) {
        let snap = self.snapshot();
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > 200 {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(self.snapshot());
            self.lines = prev.lines;
            self.row = prev.row;
            self.col = prev.col;
            self.clamp_cursor();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(self.snapshot());
            self.lines = next.lines;
            self.row = next.row;
            self.col = next.col;
            self.clamp_cursor();
        }
    }

    fn delete_char_under_cursor(&mut self) {
        let len = char_len(&self.lines[self.row]);
        if len == 0 || self.col >= len {
            return;
        }
        self.push_undo();
        let start = char_to_byte_idx(&self.lines[self.row], self.col);
        let end = char_to_byte_idx(&self.lines[self.row], self.col + 1);
        let removed = self.lines[self.row][start..end].to_string();
        self.lines[self.row].replace_range(start..end, "");
        self.yank_buffer = removed;
        self.yank_linewise = false;
        self.clamp_cursor();
    }

    fn delete_line(&mut self) {
        self.push_undo();
        self.yank_buffer = self.lines[self.row].clone();
        self.yank_linewise = true;
        if self.lines.len() == 1 {
            self.lines[0].clear();
            self.col = 0;
        } else {
            self.lines.remove(self.row);
            if self.row >= self.lines.len() {
                self.row = self.lines.len() - 1;
            }
            self.col = 0;
        }
        self.clamp_cursor();
    }

    fn delete_word(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if chars.is_empty() || self.col >= chars.len() {
            return;
        }
        self.push_undo();
        let start_col = self.col;
        let mut end_col = start_col;
        if chars[end_col].is_whitespace() {
            while end_col < chars.len() && chars[end_col].is_whitespace() {
                end_col += 1;
            }
        } else {
            let is_word = is_word_char(chars[end_col]);
            while end_col < chars.len()
                && !chars[end_col].is_whitespace()
                && is_word_char(chars[end_col]) == is_word
            {
                end_col += 1;
            }
            while end_col < chars.len() && chars[end_col].is_whitespace() {
                end_col += 1;
            }
        }
        let start_b = char_to_byte_idx(&self.lines[self.row], start_col);
        let end_b = char_to_byte_idx(&self.lines[self.row], end_col);
        self.yank_buffer = self.lines[self.row][start_b..end_b].to_string();
        self.yank_linewise = false;
        self.lines[self.row].replace_range(start_b..end_b, "");
        self.clamp_cursor();
    }

    fn yank_line(&mut self) {
        self.yank_buffer = self.lines[self.row].clone();
        self.yank_linewise = true;
    }

    fn paste(&mut self, after: bool) {
        if self.yank_buffer.is_empty() && !self.yank_linewise {
            return;
        }
        self.push_undo();
        if self.yank_linewise && self.multiline {
            let insert_row = if after { self.row + 1 } else { self.row };
            self.lines.insert(insert_row, self.yank_buffer.clone());
            self.row = insert_row;
            self.col = 0;
        } else {
            let len = char_len(&self.lines[self.row]);
            let insert_col = if after {
                (self.col + 1).min(len)
            } else {
                self.col.min(len)
            };
            let byte_idx = char_to_byte_idx(&self.lines[self.row], insert_col);
            self.lines[self.row].insert_str(byte_idx, &self.yank_buffer);
            let pasted_chars = char_len(&self.yank_buffer);
            if pasted_chars > 0 {
                self.col = insert_col + pasted_chars - 1;
            }
        }
        self.clamp_cursor();
    }

    // -----------------------------------------------------------------------
    // Word motions
    // -----------------------------------------------------------------------

    fn move_word_forward(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if chars.is_empty() {
            if self.row + 1 < self.lines.len() {
                self.row += 1;
                self.col = first_non_whitespace_col(&self.lines[self.row]);
            }
            return;
        }

        let mut idx = self.col.min(chars.len() - 1);
        if chars[idx].is_whitespace() {
            while idx < chars.len() && chars[idx].is_whitespace() {
                idx += 1;
            }
        } else {
            let is_word = is_word_char(chars[idx]);
            while idx < chars.len()
                && !chars[idx].is_whitespace()
                && is_word_char(chars[idx]) == is_word
            {
                idx += 1;
            }
            while idx < chars.len() && chars[idx].is_whitespace() {
                idx += 1;
            }
        }

        if idx < chars.len() {
            self.col = idx;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = first_non_whitespace_col(&self.lines[self.row]);
        } else {
            self.col = chars.len() - 1;
        }
    }

    fn move_word_backward(&mut self) {
        if self.col == 0 {
            if self.row > 0 {
                self.row -= 1;
                self.col = self.max_normal_col(self.row);
            }
            return;
        }
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if chars.is_empty() {
            return;
        }

        let mut idx = self.col.min(chars.len() - 1);
        idx = idx.saturating_sub(1);
        while idx > 0 && chars[idx].is_whitespace() {
            idx -= 1;
        }
        if chars[idx].is_whitespace() {
            self.col = 0;
            return;
        }
        let is_word = is_word_char(chars[idx]);
        while idx > 0 && !chars[idx - 1].is_whitespace() && is_word_char(chars[idx - 1]) == is_word
        {
            idx -= 1;
        }
        self.col = idx;
    }

    fn move_word_end(&mut self) {
        let chars: Vec<char> = self.lines[self.row].chars().collect();
        if chars.is_empty() {
            return;
        }
        let mut idx = self.col.min(chars.len() - 1);
        if idx + 1 < chars.len() {
            idx += 1;
        }
        while idx < chars.len() && chars[idx].is_whitespace() {
            idx += 1;
        }
        if idx >= chars.len() {
            self.col = chars.len() - 1;
            return;
        }
        let is_word = is_word_char(chars[idx]);
        while idx + 1 < chars.len()
            && !chars[idx + 1].is_whitespace()
            && is_word_char(chars[idx + 1]) == is_word
        {
            idx += 1;
        }
        self.col = idx;
    }

    fn max_normal_col(&self, row: usize) -> usize {
        char_len(&self.lines[row]).saturating_sub(1)
    }

    fn clamp_cursor(&mut self) {
        if self.row >= self.lines.len() {
            self.row = self.lines.len().saturating_sub(1);
        }
        let len = char_len(&self.lines[self.row]);
        match self.mode {
            ViMode::Normal => {
                self.col = self.col.min(len.saturating_sub(1));
            }
            ViMode::Insert => {
                self.col = self.col.min(len);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Word wrapping & rendering
    // -----------------------------------------------------------------------

    /// Compute word-wrapped visual lines for a given viewport width (in columns).
    pub fn wrap_lines(&self, width: usize) -> Vec<WrappedLine> {
        let width = width.max(1);
        let mut out = Vec::new();

        for (line_idx, line) in self.lines.iter().enumerate() {
            if line.is_empty() {
                out.push(WrappedLine {
                    line_idx,
                    char_start: 0,
                    char_end: 0,
                    text: String::new(),
                });
                continue;
            }

            let chars: Vec<char> = line.chars().collect();
            let mut start = 0usize;

            while start < chars.len() {
                let mut col_w = 0usize;
                let mut end = start;
                let mut last_space: Option<usize> = None;

                while end < chars.len() {
                    let ch = chars[end];
                    let cw = ch.width().unwrap_or(1);
                    if col_w + cw > width {
                        break;
                    }
                    col_w += cw;
                    if ch.is_whitespace() {
                        last_space = Some(end);
                    }
                    end += 1;
                }

                // Always advance at least 1 character to prevent infinite loops on wide chars
                if end == start {
                    end = start + 1;
                } else if end < chars.len() {
                    if let Some(sp) = last_space {
                        if sp > start {
                            end = sp + 1;
                        }
                    }
                }

                let text: String = chars[start..end].iter().collect();
                out.push(WrappedLine {
                    line_idx,
                    char_start: start,
                    char_end: end,
                    text,
                });
                start = end;
            }
        }

        out
    }

    /// Compute the visual `(row, col)` of the cursor within `wrap_lines(width)`.
    pub fn visual_cursor(&self, width: usize) -> (usize, usize) {
        let wrapped = self.wrap_lines(width);
        let width = width.max(1);
        for (vrow, wl) in wrapped.iter().enumerate() {
            if wl.line_idx != self.row {
                continue;
            }
            let is_last_for_line = wrapped
                .get(vrow + 1)
                .map(|next| next.line_idx != self.row)
                .unwrap_or(true);
            if (self.col >= wl.char_start && self.col < wl.char_end)
                || (is_last_for_line && self.col >= wl.char_start)
            {
                let rel = self.col.saturating_sub(wl.char_start);
                let vcol: usize = wl
                    .text
                    .chars()
                    .take(rel)
                    .map(|c| c.width().unwrap_or(1))
                    .sum();
                return (vrow, vcol.min(width.saturating_sub(1)));
            }
        }
        (0, 0)
    }

    /// Render the input into `area`, updating internal scroll offset so the cursor stays visible.
    ///
    /// Returns the screen `(x, y)` coordinates where the terminal cursor should be positioned
    /// when `focused` is true.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, focused: bool) -> Option<(u16, u16)> {
        if area.width == 0 || area.height == 0 {
            return None;
        }

        // Clear background
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_symbol(" ").set_style(self.text_style);
            }
        }

        let width = usize::from(area.width);
        let height = usize::from(area.height);

        if self.is_empty() && !self.placeholder.is_empty() {
            buf.set_stringn(
                area.x,
                area.y,
                &self.placeholder,
                width,
                self.placeholder_style,
            );
            return if focused {
                Some((area.x, area.y))
            } else {
                None
            };
        }

        let wrapped = self.wrap_lines(width);
        let (vrow, vcol) = self.visual_cursor(width);

        // Keep visual cursor inside viewport
        if vrow < self.scroll_y {
            self.scroll_y = vrow;
        } else if vrow >= self.scroll_y + height {
            self.scroll_y = vrow + 1 - height;
        }

        for (i, wl) in wrapped.iter().skip(self.scroll_y).take(height).enumerate() {
            let y = area.y + i as u16;
            buf.set_stringn(area.x, y, &wl.text, width, self.text_style);
        }

        if focused {
            let cursor_y = area.y + vrow.saturating_sub(self.scroll_y) as u16;
            let cursor_x = area.x + (vcol as u16).min(area.width.saturating_sub(1));
            Some((cursor_x, cursor_y))
        } else {
            None
        }
    }
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn first_non_whitespace_col(s: &str) -> usize {
    s.chars().position(|c| !c.is_whitespace()).unwrap_or(0)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn normal_motions_and_word_navigation() {
        let mut vi = ViInput::multiline();
        vi.set_text("  hello world foo\nsecond line");

        assert_eq!(vi.cursor(), (0, 0));
        vi.handle_key(key(KeyCode::Char('^')));
        assert_eq!(vi.cursor(), (0, 2)); // 'h'

        vi.handle_key(key(KeyCode::Char('w')));
        assert_eq!(vi.cursor(), (0, 8)); // 'w'

        vi.handle_key(key(KeyCode::Char('e')));
        assert_eq!(vi.cursor(), (0, 12)); // 'd'

        vi.handle_key(key(KeyCode::Char('b')));
        assert_eq!(vi.cursor(), (0, 8)); // 'w'

        vi.handle_key(key(KeyCode::Char('$')));
        assert_eq!(vi.cursor(), (0, 16)); // 'o'

        vi.handle_key(key(KeyCode::Char('0')));
        assert_eq!(vi.cursor(), (0, 0));

        vi.handle_key(key(KeyCode::Char('G')));
        assert_eq!(vi.cursor(), (1, 0));

        vi.handle_key(key(KeyCode::Char('g')));
        vi.handle_key(key(KeyCode::Char('g')));
        assert_eq!(vi.cursor(), (0, 0));
    }

    #[test]
    fn yank_delete_paste_and_undo_redo() {
        let mut vi = ViInput::multiline();
        vi.set_text("alpha beta\ngamma delta");

        // dw deletes "alpha "
        vi.handle_key(key(KeyCode::Char('d')));
        vi.handle_key(key(KeyCode::Char('w')));
        assert_eq!(vi.text(), "beta\ngamma delta");

        // undo restores "alpha beta"
        vi.handle_key(key(KeyCode::Char('u')));
        assert_eq!(vi.text(), "alpha beta\ngamma delta");

        // Ctrl-r redoes
        vi.handle_key(ctrl('r'));
        assert_eq!(vi.text(), "beta\ngamma delta");

        // yy + p duplicates line below
        vi.handle_key(key(KeyCode::Char('y')));
        vi.handle_key(key(KeyCode::Char('y')));
        vi.handle_key(key(KeyCode::Char('p')));
        assert_eq!(vi.text(), "beta\nbeta\ngamma delta");

        // dd deletes second line
        vi.handle_key(key(KeyCode::Char('d')));
        vi.handle_key(key(KeyCode::Char('d')));
        assert_eq!(vi.text(), "beta\ngamma delta");

        // P pastes above
        vi.handle_key(key(KeyCode::Char('P')));
        assert_eq!(vi.text(), "beta\nbeta\ngamma delta");
    }

    #[test]
    fn insert_multiline_editing_and_cursor_shapes() {
        let mut vi = ViInput::multiline();
        assert!(matches!(
            vi.desired_cursor_shape(),
            SetCursorStyle::SteadyBlock
        ));

        vi.handle_key(key(KeyCode::Char('i')));
        assert_eq!(vi.mode(), ViMode::Insert);
        assert!(matches!(
            vi.desired_cursor_shape(),
            SetCursorStyle::BlinkingBar
        ));

        for c in "hi".chars() {
            vi.handle_key(key(KeyCode::Char(c)));
        }
        vi.handle_key(key(KeyCode::Enter));
        for c in "there".chars() {
            vi.handle_key(key(KeyCode::Char(c)));
        }
        vi.handle_key(key(KeyCode::Backspace));
        vi.handle_key(key(KeyCode::Esc));

        assert_eq!(vi.mode(), ViMode::Normal);
        assert_eq!(vi.text(), "hi\nther");

        // o opens a line below
        vi.handle_key(key(KeyCode::Char('o')));
        vi.handle_key(key(KeyCode::Char('!')));
        vi.handle_key(key(KeyCode::Esc));
        assert_eq!(vi.text(), "hi\nther\n!");
    }

    #[test]
    fn word_wrap_splits_long_lines_cleanly() {
        let mut vi = ViInput::multiline();
        vi.set_text("hello world from dash-ui");
        let wrapped = vi.wrap_lines(12);
        assert_eq!(wrapped.len(), 2);
        assert_eq!(wrapped[0].text, "hello world ");
        assert_eq!(wrapped[1].text, "from dash-ui");

        let wrapped_narrow = vi.wrap_lines(10);
        assert_eq!(wrapped_narrow.len(), 4);
        assert_eq!(wrapped_narrow[0].text, "hello ");
        assert_eq!(wrapped_narrow[1].text, "world ");
        assert_eq!(wrapped_narrow[2].text, "from ");
        assert_eq!(wrapped_narrow[3].text, "dash-ui");
    }

    #[test]
    fn insert_str_handles_single_line_and_multiline_paste_with_undo() {
        // Single-line paste normalizes CRLF/CR/LF and strips trailing newlines
        let mut single = ViInput::single_line();
        single.insert_str("prefix ");
        single.insert_str("{\"id\": 1,\r\n\"secret\": 2}\r\n");
        assert_eq!(single.text(), "prefix {\"id\": 1, \"secret\": 2}");
        assert_eq!(single.cursor(), (0, single.text().chars().count()));

        // Undo reverts the last paste cleanly
        single.set_mode(ViMode::Normal);
        single.handle_key(key(KeyCode::Char('u')));
        assert_eq!(single.text(), "prefix ");

        // Multi-line paste splits lines at cursor and preserves tail
        let mut multi = ViInput::new(true, ViMode::Insert);
        multi.set_text("startend");
        multi.col = 5; // between "start" and "end"
        multi.insert_str("[\r\n  line1\r  line2\n]");
        assert_eq!(multi.text(), "start[\n  line1\n  line2\n]end");
        assert_eq!(multi.cursor(), (3, 1)); // right after ']' before "end"

        // Undo restores original single line
        multi.set_mode(ViMode::Normal);
        multi.handle_key(key(KeyCode::Char('u')));
        assert_eq!(multi.text(), "startend");
    }

    #[test]
    fn ctrl_enter_submits_multiline_in_insert_and_normal_modes() {
        let mut vi = ViInput::new(true, ViMode::Insert);
        vi.set_text("hello");
        vi.set_cursor(0, 5);

        // C-↵ submits in Insert mode without inserting a newline
        assert_eq!(
            vi.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            ViAction::Submit
        );
        assert_eq!(vi.text(), "hello");

        // A-↵ does not insert a newline in multiline Insert mode
        assert_eq!(
            vi.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            ViAction::Ignored
        );
        assert_eq!(vi.text(), "hello");

        // C-↵ also submits in Normal mode
        vi.set_mode(ViMode::Normal);
        assert_eq!(
            vi.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            ViAction::Submit
        );
        assert_eq!(vi.text(), "hello");
    }
}
