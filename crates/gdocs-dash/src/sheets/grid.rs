//! In-memory Google Sheets workbook & worksheet grid state with incremental chunk loading,
//! merged cell lookups, viewport-proportional column auto-fit, and search.

use unicode_width::UnicodeWidthStr;

use crate::model::sheet::{CellData, GoogleSpreadsheet, GridData, GridRange, SheetPayload};
use crate::sheets::a1::col_index_to_letters;

/// Default row chunk size for incremental scroll loading.
pub const SHEET_CHUNK_ROWS: usize = 200;

#[derive(Debug, Clone)]
pub struct WorksheetGrid {
    pub sheet_id: i64,
    pub title: String,
    pub total_rows: usize,
    pub total_cols: usize,
    pub frozen_rows: usize,
    pub frozen_cols: usize,
    pub merges: Vec<GridRange>,
    /// Loaded rows indexed from row 0 (`rows.len()` == `loaded_rows`).
    pub rows: Vec<Vec<CellData>>,
    pub loaded_rows: usize,
    pub column_pixel_widths: Vec<u32>,
    pub has_loaded_initial: bool,
}

impl WorksheetGrid {
    pub fn from_payload(payload: &SheetPayload) -> Self {
        let gp = &payload.properties.grid_properties;
        let mut grid = Self {
            sheet_id: payload.properties.sheet_id,
            title: payload.properties.title.clone(),
            total_rows: gp.row_count.max(1),
            total_cols: gp.column_count.max(1),
            frozen_rows: gp.frozen_row_count,
            frozen_cols: gp.frozen_column_count,
            merges: payload.merges.clone(),
            rows: Vec::new(),
            loaded_rows: 0,
            column_pixel_widths: Vec::new(),
            has_loaded_initial: false,
        };
        for gd in &payload.data {
            grid.apply_grid_data(gd);
        }
        grid
    }

    /// Merge a fetched `GridData` chunk into `self.rows`.
    pub fn apply_grid_data(&mut self, gd: &GridData) {
        self.has_loaded_initial = true;
        if self.column_pixel_widths.is_empty() && !gd.column_metadata.is_empty() {
            self.column_pixel_widths = gd
                .column_metadata
                .iter()
                .map(|m| m.pixel_size.unwrap_or(100))
                .collect();
        }
        let end_row = gd.start_row + gd.row_data.len();
        if self.rows.len() < end_row {
            self.rows.resize_with(end_row, Vec::new);
        }
        for (offset, row_data) in gd.row_data.iter().enumerate() {
            let r_idx = gd.start_row + offset;
            let row = &mut self.rows[r_idx];
            let need_cols = gd.start_column + row_data.values.len();
            if row.len() < need_cols {
                row.resize_with(need_cols, CellData::default);
            }
            for (c_off, cell) in row_data.values.iter().enumerate() {
                row[gd.start_column + c_off] = cell.clone();
            }
            self.total_cols = self.total_cols.max(need_cols);
        }
        self.loaded_rows = self.loaded_rows.max(end_row);
        self.total_rows = self.total_rows.max(self.loaded_rows);
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&CellData> {
        self.rows.get(row).and_then(|r| r.get(col))
    }

    pub fn cell_mut(&mut self, row: usize, col: usize) -> &mut CellData {
        if self.rows.len() <= row {
            self.rows.resize_with(row + 1, Vec::new);
        }
        let r = &mut self.rows[row];
        if r.len() <= col {
            r.resize_with(col + 1, CellData::default);
        }
        self.loaded_rows = self.loaded_rows.max(row + 1);
        self.total_rows = self.total_rows.max(row + 1);
        self.total_cols = self.total_cols.max(col + 1);
        &mut r[col]
    }

    pub fn display_value(&self, row: usize, col: usize) -> String {
        self.cell(row, col)
            .map(CellData::display_value)
            .unwrap_or_default()
    }

    pub fn editable_value(&self, row: usize, col: usize) -> String {
        self.cell(row, col)
            .map(CellData::editable_value)
            .unwrap_or_default()
    }

    /// Return the merge range covering `(row, col)`, if any.
    pub fn merge_at(&self, row: usize, col: usize) -> Option<GridRange> {
        self.merges.iter().copied().find(|m| m.contains(row, col))
    }

    /// Compute viewport-proportional column widths for columns `[0..total_cols]`
    /// based on sampled visible/loaded rows and available grid width.
    pub fn compute_col_widths(&self, viewport_width: usize) -> Vec<usize> {
        let cols = self.total_cols.clamp(1, 200);
        let mut widths = vec![6usize; cols];
        let sample_rows = self.rows.len().min(120);

        for (c, slot) in widths.iter_mut().enumerate().take(cols) {
            let header_w = col_index_to_letters(c).len() + 2;
            let mut max_w = header_w.max(6);
            for r in 0..sample_rows {
                // Skip merged cells spanning multiple columns when auto-fitting single column
                if let Some(m) = self.merge_at(r, c) {
                    if m.end_column_index > m.start_column_index + 1 {
                        continue;
                    }
                }
                if let Some(cell) = self.cell(r, c) {
                    let first_line_w = cell
                        .display_value()
                        .lines()
                        .map(UnicodeWidthStr::width)
                        .max()
                        .unwrap_or(0);
                    max_w = max_w.max(first_line_w + 2);
                }
            }
            // Cap individual column width proportional to viewport so wide prose doesn't eat screen
            let cap = (viewport_width / 3).clamp(16, 40);
            *slot = max_w.clamp(6, cap);
        }
        widths
    }

    /// Find all `(row, col)` cells matching a case-insensitive substring query.
    pub fn search_cells(&self, query: &str) -> Vec<(usize, usize)> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for (r_idx, row) in self.rows.iter().enumerate() {
            for (c_idx, cell) in row.iter().enumerate() {
                if cell.display_value().to_ascii_lowercase().contains(&needle)
                    || cell.editable_value().to_ascii_lowercase().contains(&needle)
                {
                    matches.push((r_idx, c_idx));
                }
            }
        }
        matches
    }

    pub fn needs_more_rows(&self, visible_bottom_row: usize) -> bool {
        self.loaded_rows < self.total_rows && visible_bottom_row + 40 >= self.loaded_rows
    }
}

#[derive(Debug, Clone)]
pub struct WorkbookState {
    pub spreadsheet_id: String,
    pub title: String,
    pub sheets: Vec<WorksheetGrid>,
    pub active_sheet: usize,
}

impl WorkbookState {
    pub fn from_spreadsheet(ss: &GoogleSpreadsheet, target_gid: Option<i64>) -> Self {
        let sheets: Vec<WorksheetGrid> =
            ss.sheets.iter().map(WorksheetGrid::from_payload).collect();
        let active_sheet = target_gid
            .and_then(|gid| sheets.iter().position(|s| s.sheet_id == gid))
            .unwrap_or(0);
        Self {
            spreadsheet_id: ss.spreadsheet_id.clone(),
            title: ss.properties.title.clone(),
            sheets,
            active_sheet,
        }
    }

    pub fn active(&self) -> Option<&WorksheetGrid> {
        self.sheets.get(self.active_sheet)
    }

    pub fn active_mut(&mut self) -> Option<&mut WorksheetGrid> {
        self.sheets.get_mut(self.active_sheet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::sheet::{ExtendedValue, RowData, SheetProperties};

    #[test]
    fn incremental_chunk_merges_and_autofits_columns() {
        let mut grid = WorksheetGrid::from_payload(&SheetPayload {
            properties: SheetProperties {
                sheet_id: 0,
                title: "Budget".into(),
                index: 0,
                grid_properties: crate::model::sheet::GridProperties {
                    row_count: 500,
                    column_count: 4,
                    frozen_row_count: 1,
                    frozen_column_count: 0,
                },
                tab_color: None,
            },
            data: vec![],
            merges: vec![],
        });

        grid.apply_grid_data(&GridData {
            start_row: 0,
            start_column: 0,
            row_data: vec![RowData {
                values: vec![
                    CellData {
                        formatted_value: Some("Department".into()),
                        ..Default::default()
                    },
                    CellData {
                        formatted_value: Some("$120,000".into()),
                        effective_value: Some(ExtendedValue {
                            number_value: Some(120000.0),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                ],
            }],
            column_metadata: vec![],
        });

        assert_eq!(grid.loaded_rows, 1);
        assert_eq!(grid.display_value(0, 0), "Department");
        assert!(grid.needs_more_rows(0));

        let widths = grid.compute_col_widths(120);
        assert!(widths[0] >= 12);
        assert!(widths[1] >= 10);
        assert_eq!(grid.search_cells("dept").len(), 0);
        assert_eq!(grid.search_cells("depart"), vec![(0, 0)]);
    }
}
