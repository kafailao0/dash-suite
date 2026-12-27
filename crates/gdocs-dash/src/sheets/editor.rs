//! Cell-anchored floating multi-line Google Sheets cell editor + structured RFC4180 clipboard
//! with automatic relative A1 formula shifting and unified local Undo/Redo (values, notes, format).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::model::sheet::{CellData, CellFormat, ExtendedValue};
use crate::sheets::a1::{format_cell_a1, shift_formula_references};

/// Movement direction requested when committing a cell edit (`Enter`, `Tab`, `Shift+Tab`, `Esc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellCommitMove {
    Stay,
    Down,
    Right,
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellEditorAction {
    None,
    Cancel,
    Commit {
        row: usize,
        col: usize,
        new_value: String,
        move_after: CellCommitMove,
    },
}

/// Cell-anchored floating multi-line cell editor overlay (`i`/`a`/`A`/`I`/`Enter`/`F2`/`s`).
#[derive(Debug, Clone)]
pub struct FloatingCellEditor {
    pub open: bool,
    pub row: usize,
    pub col: usize,
    pub input: ViInput,
}

impl Default for FloatingCellEditor {
    fn default() -> Self {
        Self {
            open: false,
            row: 0,
            col: 0,
            input: ViInput::new(true, ViMode::Insert).with_placeholder("Enter value or =FORMULA"),
        }
    }
}

impl FloatingCellEditor {
    pub fn open_cell(&mut self, row: usize, col: usize, initial_value: &str) {
        self.open_cell_with_opts(row, col, initial_value, false, false);
    }

    /// Open editor on `(row, col)` with explicit cursor placement (`cursor_at_start` for `I`)
    /// or `clear_existing` (for `s` replace).
    pub fn open_cell_with_opts(
        &mut self,
        row: usize,
        col: usize,
        initial_value: &str,
        cursor_at_start: bool,
        clear_existing: bool,
    ) {
        self.open = true;
        self.row = row;
        self.col = col;
        self.input.clear();
        self.input.set_mode(ViMode::Insert);
        if !clear_existing && !initial_value.is_empty() {
            self.input.insert_str(initial_value);
            if cursor_at_start {
                self.input.set_cursor(0, 0);
            }
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CellEditorAction {
        if !self.open {
            return CellEditorAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // Ctrl+C cancels cleanly WITHOUT saving or quitting!
        if ctrl && key.code == KeyCode::Char('c') {
            self.open = false;
            return CellEditorAction::Cancel;
        }
        // Emacs shortcuts inside cell editor (`Ctrl+a`, `Ctrl+e`, `Ctrl+w`, `Ctrl+u`)
        if ctrl {
            match key.code {
                KeyCode::Char('a') => {
                    let _ = self
                        .input
                        .handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
                    return CellEditorAction::None;
                }
                KeyCode::Char('e') => {
                    let _ = self
                        .input
                        .handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
                    return CellEditorAction::None;
                }
                KeyCode::Char('w') => {
                    // Delete previous word on current line
                    let _ = self
                        .input
                        .handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
                    return CellEditorAction::None;
                }
                KeyCode::Char('u') => {
                    // Clear to start of current line, preserving row `r`!
                    let (r, c) = self.input.cursor();
                    if c > 0 {
                        let lines = self.input.lines().to_vec();
                        if let Some(line) = lines.get(r) {
                            let rest: String = line.chars().skip(c).collect();
                            let mut new_lines = lines;
                            new_lines[r] = rest;
                            self.input.set_text(&new_lines.join("\n"));
                            self.input.set_mode(ViMode::Insert);
                            self.input.set_cursor(r, 0);
                        }
                    }
                    return CellEditorAction::None;
                }
                _ => {}
            }
        }

        // Shift+Enter or Alt+Enter inserts a literal newline inside the cell
        if key.code == KeyCode::Enter
            && (key.modifiers.contains(KeyModifiers::SHIFT)
                || key.modifiers.contains(KeyModifiers::ALT))
        {
            self.input.insert_str("\n");
            return CellEditorAction::None;
        }
        // Plain Enter commits & moves down
        if key.code == KeyCode::Enter {
            let val = self.input.text();
            self.open = false;
            return CellEditorAction::Commit {
                row: self.row,
                col: self.col,
                new_value: val,
                move_after: CellCommitMove::Down,
            };
        }
        // Tab commits & moves right; BackTab commits & moves left
        if key.code == KeyCode::Tab {
            let val = self.input.text();
            self.open = false;
            return CellEditorAction::Commit {
                row: self.row,
                col: self.col,
                new_value: val,
                move_after: CellCommitMove::Right,
            };
        }
        if key.code == KeyCode::BackTab {
            let val = self.input.text();
            self.open = false;
            return CellEditorAction::Commit {
                row: self.row,
                col: self.col,
                new_value: val,
                move_after: CellCommitMove::Left,
            };
        }
        // Esc saves & stays on cell
        if key.code == KeyCode::Esc {
            let val = self.input.text();
            self.open = false;
            return CellEditorAction::Commit {
                row: self.row,
                col: self.col,
                new_value: val,
                move_after: CellCommitMove::Stay,
            };
        }

        let _ = self.input.handle_key(key);
        let _ = ViAction::Handled;
        CellEditorAction::None
    }

    /// Render the floating cell editor anchored right over `anchor_rect` (expanding cleanly to the
    /// grid right/bottom edges so surrounding rows & headers stay visible!), falling back to centered.
    pub fn render_anchored(
        &mut self,
        area: Rect,
        anchor_rect: Option<Rect>,
        buf: &mut Buffer,
    ) -> Option<(u16, u16)> {
        if !self.open || area.width < 20 || area.height < 5 {
            return None;
        }

        let content_lines = self.input.lines().len().clamp(2, 10);
        let max_line_w = self
            .input
            .lines()
            .iter()
            .map(|l| unicode_width::UnicodeWidthStr::width(l.as_str()))
            .max()
            .unwrap_or(24);
        let desired_w = (max_line_w as u16 + 10).clamp(44, 84);
        let desired_h = (content_lines as u16 + 4).clamp(5, 14);

        let rect = if let Some(anchor) = anchor_rect {
            let max_w = area.width.saturating_sub(2);
            let max_h = area.height.saturating_sub(2);
            let w = desired_w.max(anchor.width + 2).min(max_w);
            let h = desired_h.min(max_h);
            let mut x = anchor.x.saturating_sub(1);
            if x + w > area.x + area.width {
                x = (area.x + area.width).saturating_sub(w);
            }
            x = x.max(area.x);
            let mut y = anchor.y.saturating_sub(1);
            if y + h > area.y + area.height {
                y = (area.y + area.height).saturating_sub(h);
            }
            y = y.max(area.y);
            Rect::new(x, y, w, h)
        } else {
            centered_fixed_rect(
                desired_w.min(area.width.saturating_sub(4)),
                desired_h.min(area.height.saturating_sub(2)),
                area,
            )
        };

        Clear.render(rect, buf);

        let a1 = format_cell_a1(self.row, self.col);
        let block = Block::default()
            .title(format!(" Edit {a1} "))
            .title_alignment(Alignment::Left)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::success_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 2 || inner.width < 8 {
            return None;
        }

        let input_area = Rect::new(
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            inner.height.saturating_sub(1),
        );
        let cursor = self.input.render(input_area, buf, true);

        let hint_text = if inner.width >= 72 {
            "Enter:Down · Tab:Right · S-Enter:Newline · Esc:Save · Ctrl+C:Cancel"
        } else {
            "Enter/Tab:Save · S-Enter:NL · Esc:Stay · ^C:Cancel"
        };
        Paragraph::new(Line::from(Span::styled(hint_text, theme::dim_style()))).render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width.saturating_sub(2),
                1,
            ),
            buf,
        );

        cursor
    }
}

/// Structured clipboard storing raw cell values/formulas + origin for relative A1 shifting on paste.
#[derive(Debug, Clone, Default)]
pub struct SheetClipboard {
    pub origin_row: usize,
    pub origin_col: usize,
    pub cells: Vec<Vec<String>>,
}

impl SheetClipboard {
    /// Materialize pasted `(target_row, target_col, shifted_value)` entries relative to `(dest_row, dest_col)`.
    pub fn paste_at(&self, dest_row: usize, dest_col: usize) -> Vec<(usize, usize, String)> {
        let dr = dest_row as isize - self.origin_row as isize;
        let dc = dest_col as isize - self.origin_col as isize;
        let mut out = Vec::new();
        for (r_off, row) in self.cells.iter().enumerate() {
            for (c_off, raw) in row.iter().enumerate() {
                let shifted = shift_formula_references(raw, dr, dc);
                out.push((dest_row + r_off, dest_col + c_off, shifted));
            }
        }
        out
    }
}

/// Apply a user-entered string locally into a `CellData` so the grid reflects edits immediately
/// before the async `values:batchUpdate` response returns.
pub fn apply_local_cell_edit(cell: &mut CellData, raw_value: &str) {
    if raw_value.is_empty() {
        cell.user_entered_value = None;
        cell.effective_value = None;
        cell.formatted_value = Some(String::new());
        return;
    }
    if raw_value.starts_with('=') {
        cell.user_entered_value = Some(ExtendedValue {
            formula_value: Some(raw_value.to_string()),
            ..Default::default()
        });
        cell.formatted_value = Some(raw_value.to_string());
    } else if let Ok(num) = raw_value.trim().parse::<f64>() {
        cell.user_entered_value = Some(ExtendedValue {
            number_value: Some(num),
            ..Default::default()
        });
        cell.effective_value = cell.user_entered_value.clone();
        cell.formatted_value = Some(raw_value.trim().to_string());
    } else if raw_value.eq_ignore_ascii_case("true") || raw_value.eq_ignore_ascii_case("false") {
        let b = raw_value.eq_ignore_ascii_case("true");
        cell.user_entered_value = Some(ExtendedValue {
            bool_value: Some(b),
            ..Default::default()
        });
        cell.effective_value = cell.user_entered_value.clone();
        cell.formatted_value = Some(if b { "TRUE" } else { "FALSE" }.to_string());
    } else {
        cell.user_entered_value = Some(ExtendedValue {
            string_value: Some(raw_value.to_string()),
            ..Default::default()
        });
        cell.effective_value = cell.user_entered_value.clone();
        cell.formatted_value = Some(raw_value.to_string());
    }
}

/// Unified undo/redo change entry covering cell values, clears, pastes, notes, and formatting!
#[derive(Debug, Clone)]
pub enum SheetUndoEntry {
    CellValues {
        sheet_idx: usize,
        changes: Vec<(usize, usize, String, String)>, // (row, col, old_raw, new_raw)
    },
    CellNote {
        sheet_idx: usize,
        row: usize,
        col: usize,
        old_note: Option<String>,
        new_note: Option<String>,
    },
    CellFormats {
        sheet_idx: usize,
        changes: Vec<(usize, usize, Option<CellFormat>, Option<CellFormat>)>,
    },
    CellHyperlink {
        sheet_idx: usize,
        row: usize,
        col: usize,
        old_raw: String,
        old_url: Option<String>,
        new_raw: String,
        new_url: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_paste_shifts_relative_formulas() {
        let cb = SheetClipboard {
            origin_row: 1,
            origin_col: 1,
            cells: vec![vec!["=SUM(B1:B10)".to_string(), "Total".to_string()]],
        };
        let pasted = cb.paste_at(4, 3); // dr=+3, dc=+2
        assert_eq!(
            pasted,
            vec![
                (4, 3, "=SUM(D4:D13)".to_string()),
                (4, 4, "Total".to_string()),
            ]
        );
    }

    #[test]
    fn floating_cell_editor_handles_shift_enter_tab_esc_and_ctrl_c() {
        let mut ed = FloatingCellEditor::default();
        ed.open_cell(2, 1, "Line 1");
        let a1 = ed.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(a1, CellEditorAction::None);
        ed.input.insert_str("Line 2");

        let a2 = ed.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(
            a2,
            CellEditorAction::Commit {
                row: 2,
                col: 1,
                new_value: "Line 1\nLine 2".to_string(),
                move_after: CellCommitMove::Right,
            }
        );

        ed.open_cell(0, 0, "abc");
        let a3 = ed.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(a3, CellEditorAction::Cancel);
        assert!(!ed.open);
    }

    #[test]
    fn floating_cell_editor_ctrl_w_ctrl_u_and_i_multiline_cursor() {
        let mut ed = FloatingCellEditor::default();

        // `I` (cursor_at_start=true) on multi-line cell lands at (0, 0), not last line col 0!
        ed.open_cell_with_opts(0, 0, "first line\nsecond line", true, false);
        assert_eq!(ed.input.cursor(), (0, 0));

        // `Ctrl+W` deletes previous word before cursor
        ed.open_cell(0, 0, "alpha beta gamma");
        ed.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(ed.input.text(), "alpha beta ");

        // `Ctrl+U` on line 1 deletes to start of line 1 and keeps cursor at (1, 0)!
        ed.open_cell(0, 0, "row0\nfoo bar");
        // Move cursor left 3 chars (before "bar") on row 1
        for _ in 0..3 {
            ed.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        }
        assert_eq!(ed.input.cursor(), (1, 4));
        ed.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(ed.input.text(), "row0\nbar");
        assert_eq!(ed.input.cursor(), (1, 0));
    }
}
