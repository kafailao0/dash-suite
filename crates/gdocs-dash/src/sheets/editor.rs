//! Untruncated floating multi-line Google Sheets cell editor + structured yank/paste buffer
//! with automatic relative A1 formula shifting and local undo/redo.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::model::sheet::{CellData, ExtendedValue};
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

/// Untruncated floating multi-line cell editor overlay (`i` / `Enter`).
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
        self.open = true;
        self.row = row;
        self.col = col;
        self.input.clear();
        self.input.set_mode(ViMode::Insert);
        if !initial_value.is_empty() {
            self.input.insert_str(initial_value);
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CellEditorAction {
        if !self.open {
            return CellEditorAction::None;
        }
        // Ctrl+C cancels without saving
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.open = false;
            return CellEditorAction::Cancel;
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

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let line_count = self.input.lines().len().clamp(3, 12);
        let h = (line_count as u16 + 4).min(area.height.saturating_sub(2));
        let w = area.width.saturating_sub(8).clamp(36, 84);
        let rect = centered_fixed_rect(w, h, area);
        Clear.render(rect, buf);

        let a1 = format_cell_a1(self.row, self.col);
        let block = Block::default()
            .title(format!(" Edit Cell {a1} "))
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

        let hint = Line::from(Span::styled(
            "Enter: Save+Down · Tab: Save+Right · Shift+Enter: Newline · Esc: Save+Stay · Ctrl+C: Cancel",
            theme::dim_style(),
        ));
        Paragraph::new(hint).render(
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
        // Show formula text until Google Sheets recalculates on next sync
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

/// Undo/redo cell change entry for a worksheet.
#[derive(Debug, Clone)]
pub struct SheetUndoGroup {
    pub sheet_idx: usize,
    pub changes: Vec<(usize, usize, String, String)>, // (row, col, old_raw, new_raw)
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
    fn floating_cell_editor_handles_shift_enter_tab_and_esc() {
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
    }
}
