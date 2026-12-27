//! In-memory Google Sheets workbook & worksheet grid state with incremental 500-row chunk loading,
//! hidden row/col skipping, merge-aware navigation & block jumps, `p85` + fill-density proportional
//! column auto-fit, search (values + formulas + notes), and Visual range statistics.

use std::collections::{HashMap, HashSet};

use unicode_width::UnicodeWidthStr;

use crate::model::doc::RgbColor;
use crate::model::sheet::{CellData, GoogleSpreadsheet, GridData, GridRange, SheetPayload};
use crate::sheets::a1::col_index_to_letters;

/// Row chunk size for incremental loading (scroll, `G`, search jump, comment jump).
pub const SHEET_CHUNK_ROWS: usize = 500;
/// Maximum columns fetched per chunk.
pub const SHEET_MAX_COLS: usize = 80;

/// Live aggregate statistics over a Visual cell selection (merge-aware).
#[derive(Debug, Clone, Default)]
pub struct SelectionStats {
    pub total_cells: usize,
    pub non_empty: usize,
    pub numeric_count: usize,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
}

impl SelectionStats {
    pub fn format_summary(&self) -> String {
        if self.numeric_count > 0 {
            let avg = self.sum / (self.numeric_count as f64);
            format!(
                "Count:{} · Sum:{} · Avg:{} · Min:{} · Max:{}",
                self.numeric_count,
                fmt_stat_num(self.sum),
                fmt_stat_num(avg),
                fmt_stat_num(self.min),
                fmt_stat_num(self.max)
            )
        } else {
            format!("Cells:{} · Non-empty:{}", self.total_cells, self.non_empty)
        }
    }
}

fn fmt_stat_num(v: f64) -> String {
    if (v.fract()).abs() < 1e-6 && v.abs() < 1e14 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}

#[derive(Debug, Clone)]
pub struct WorksheetGrid {
    pub sheet_id: i64,
    pub title: String,
    pub hidden: bool,
    pub tab_color: Option<RgbColor>,
    pub total_rows: usize,
    pub total_cols: usize,
    pub frozen_rows: usize,
    pub frozen_cols: usize,
    pub merges: Vec<GridRange>,
    pub basic_filter_range: Option<GridRange>,
    pub charts: Vec<String>,
    /// Loaded rows indexed from row 0 (`rows.len()` == `loaded_rows`).
    pub rows: Vec<Vec<CellData>>,
    pub loaded_rows: usize,
    pub row_hidden: Vec<bool>,
    pub col_hidden: Vec<bool>,
    pub column_pixel_widths: Vec<u32>,
    /// User manual column width overrides (`[` / `]` `±4`).
    pub col_width_overrides: HashMap<usize, usize>,
    pub has_loaded_initial: bool,
}

impl WorksheetGrid {
    pub fn from_payload(payload: &SheetPayload) -> Self {
        let gp = &payload.properties.grid_properties;
        let charts: Vec<String> = payload
            .charts
            .iter()
            .filter_map(|c| c.spec.title.clone().filter(|t| !t.trim().is_empty()))
            .collect();
        let mut grid = Self {
            sheet_id: payload.properties.sheet_id,
            title: payload.properties.title.clone(),
            hidden: payload.properties.hidden,
            tab_color: payload.properties.effective_tab_color(),
            total_rows: gp.row_count.max(1),
            total_cols: gp.column_count.max(1),
            frozen_rows: gp.frozen_row_count,
            frozen_cols: gp.frozen_column_count,
            merges: payload.merges.clone(),
            basic_filter_range: payload.basic_filter.as_ref().and_then(|f| f.range),
            charts,
            rows: Vec::new(),
            loaded_rows: 0,
            row_hidden: Vec::new(),
            col_hidden: Vec::new(),
            column_pixel_widths: Vec::new(),
            col_width_overrides: HashMap::new(),
            has_loaded_initial: false,
        };
        for gd in &payload.data {
            grid.apply_grid_data(gd);
        }
        grid
    }

    /// Merge a fetched `GridData` chunk into `self.rows` (plus row/col hidden metadata).
    pub fn apply_grid_data(&mut self, gd: &GridData) {
        self.apply_grid_data_for_range(gd, None);
    }

    /// Merge a fetched `GridData` chunk for a requested 1-based inclusive end row so trailing
    /// blank rows omitted by the Sheets API still advance `loaded_rows` without looping forever.
    pub fn apply_grid_data_for_range(&mut self, gd: &GridData, requested_end_row: Option<usize>) {
        self.has_loaded_initial = true;
        if self.column_pixel_widths.is_empty() && !gd.column_metadata.is_empty() {
            self.column_pixel_widths = gd
                .column_metadata
                .iter()
                .map(|m| m.pixel_size.unwrap_or(100))
                .collect();
        }
        if !gd.column_metadata.is_empty() {
            let need = gd.start_column + gd.column_metadata.len();
            if self.col_hidden.len() < need {
                self.col_hidden.resize(need, false);
            }
            for (i, m) in gd.column_metadata.iter().enumerate() {
                self.col_hidden[gd.start_column + i] = m.is_hidden();
            }
        }
        if !gd.row_metadata.is_empty() {
            let need = gd.start_row + gd.row_metadata.len();
            if self.row_hidden.len() < need {
                self.row_hidden.resize(need, false);
            }
            for (i, m) in gd.row_metadata.iter().enumerate() {
                self.row_hidden[gd.start_row + i] = m.is_hidden();
            }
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
        let data_end = gd.start_row + gd.row_data.len().max(gd.row_metadata.len());
        let req_end = requested_end_row.unwrap_or(0).min(self.total_rows);
        self.loaded_rows = self.loaded_rows.max(data_end).max(req_end);
        self.total_rows = self.total_rows.max(self.loaded_rows);
    }

    pub fn is_row_hidden(&self, row: usize) -> bool {
        self.row_hidden.get(row).copied().unwrap_or(false)
    }

    pub fn is_col_hidden(&self, col: usize) -> bool {
        self.col_hidden.get(col).copied().unwrap_or(false)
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
        let (ar, ac) = self.anchor_of(row, col);
        self.cell(ar, ac)
            .map(CellData::display_value)
            .unwrap_or_default()
    }

    pub fn editable_value(&self, row: usize, col: usize) -> String {
        let (ar, ac) = self.anchor_of(row, col);
        self.cell(ar, ac)
            .map(CellData::editable_value)
            .unwrap_or_default()
    }

    /// Return the merge range covering `(row, col)`, if any.
    pub fn merge_at(&self, row: usize, col: usize) -> Option<GridRange> {
        self.merges.iter().copied().find(|m| m.contains(row, col))
    }

    /// Resolve any cell inside a merged region to its top-left anchor `(start_row, start_col)`.
    pub fn anchor_of(&self, row: usize, col: usize) -> (usize, usize) {
        if let Some(m) = self.merge_at(row, col) {
            (m.start_row_index, m.start_column_index)
        } else {
            (row, col)
        }
    }

    /// Merge-aware cursor step that cleanly exits the current merged span and skips hidden rows/cols.
    pub fn move_cell(&self, row: usize, col: usize, dr: isize, dc: isize) -> (usize, usize) {
        let max_r = self.total_rows.saturating_sub(1);
        let max_c = self.total_cols.saturating_sub(1);
        let mut r = row.min(max_r);
        let mut c = col.min(max_c);

        if dr != 0 {
            let step = dr.signum();
            let count = dr.unsigned_abs();
            for _ in 0..count {
                if let Some(m) = self.merge_at(r, c) {
                    if step > 0 {
                        r = m.end_row_index.min(max_r);
                    } else {
                        r = m.start_row_index.saturating_sub(1);
                    }
                } else {
                    r = (r as isize + step).clamp(0, max_r as isize) as usize;
                }
                while self.is_row_hidden(r) {
                    let next = (r as isize + step).clamp(0, max_r as isize) as usize;
                    if next == r {
                        break;
                    }
                    r = next;
                }
            }
        }

        if dc != 0 {
            let step = dc.signum();
            let count = dc.unsigned_abs();
            for _ in 0..count {
                if let Some(m) = self.merge_at(r, c) {
                    if step > 0 {
                        c = m.end_column_index.min(max_c);
                    } else {
                        c = m.start_column_index.saturating_sub(1);
                    }
                } else {
                    c = (c as isize + step).clamp(0, max_c as isize) as usize;
                }
                while self.is_col_hidden(c) {
                    let next = (c as isize + step).clamp(0, max_c as isize) as usize;
                    if next == c {
                        break;
                    }
                    c = next;
                }
            }
        }

        self.anchor_of(r, c)
    }

    /// Excel-style block jump (`w`/`b`/`{`/`}`): jump to the end of the current non-empty run or
    /// the start of the next non-empty cell in direction `(dr, dc)`.
    pub fn block_jump(&self, row: usize, col: usize, dr: isize, dc: isize) -> (usize, usize) {
        let max_r = self.rows.len().saturating_sub(1).max(row);
        let max_c = self.total_cols.saturating_sub(1);
        let is_non_empty = |r: usize, c: usize| -> bool {
            let (ar, ac) = self.anchor_of(r, c);
            self.cell(ar, ac).is_some_and(|cd| !cd.is_empty())
        };

        let mut cur = (row, col);
        let next1 = self.move_cell(cur.0, cur.1, dr, dc);
        if next1 == cur {
            return cur;
        }
        let start_filled = is_non_empty(cur.0, cur.1);
        let next_filled = is_non_empty(next1.0, next1.1);

        if start_filled && next_filled {
            // Walk until just before an empty cell (or boundary)
            cur = next1;
            loop {
                let cand = self.move_cell(cur.0, cur.1, dr, dc);
                if cand == cur || cand.0 > max_r || cand.1 > max_c || !is_non_empty(cand.0, cand.1)
                {
                    break;
                }
                cur = cand;
            }
            cur
        } else {
            // Walk across empties until hitting a non-empty cell (or boundary)
            cur = next1;
            while !is_non_empty(cur.0, cur.1) {
                let cand = self.move_cell(cur.0, cur.1, dr, dc);
                if cand == cur || cand.0 > max_r || cand.1 > max_c {
                    break;
                }
                cur = cand;
            }
            cur
        }
    }

    /// Last populated row index (`0` if empty).
    pub fn last_populated_row(&self) -> usize {
        self.rows
            .iter()
            .rposition(|row| row.iter().any(|c| !c.is_empty()))
            .unwrap_or(0)
    }

    /// Last populated column index (`0` if empty).
    pub fn last_populated_col(&self) -> usize {
        self.rows
            .iter()
            .filter_map(|row| row.iter().rposition(|c| !c.is_empty()))
            .max()
            .unwrap_or(0)
    }

    /// Compute `p85` + column fill-density proportional column widths for `[0..total_cols]`:
    /// - Samples up to 250 loaded rows.
    /// - Computes `p85` line width per column; sparse columns (`density < 0.30`) are capped at 20.
    /// - When `<= 12` populated visible columns exist, fits proportionally into `viewport_width`,
    ///   locking compact token columns (`<= 15`) so prose columns absorb extra room cleanly.
    /// - Honors manual `col_width_overrides` (`[`/`]` `±4`).
    pub fn compute_col_widths(&self, viewport_width: usize) -> Vec<usize> {
        let cols = self.total_cols.clamp(1, 200);
        let mut widths = vec![6usize; cols];
        let sample_rows = self.rows.len().min(250);
        let mut populated_cols: Vec<usize> = Vec::new();

        for (c, slot) in widths.iter_mut().enumerate().take(cols) {
            if self.is_col_hidden(c) {
                *slot = 0;
                continue;
            }
            if let Some(&manual) = self.col_width_overrides.get(&c) {
                *slot = manual.clamp(4, 80);
                populated_cols.push(c);
                continue;
            }
            let header_w = col_index_to_letters(c).len() + 2;
            let mut non_empty_widths: Vec<usize> = Vec::new();

            for r in 0..sample_rows {
                if self.is_row_hidden(r) {
                    continue;
                }
                if let Some(m) = self.merge_at(r, c) {
                    if m.end_column_index > m.start_column_index + 1 {
                        continue;
                    }
                }
                if let Some(cell) = self.cell(r, c) {
                    let disp = cell.display_value();
                    if !disp.is_empty() {
                        let line_w = disp.lines().map(UnicodeWidthStr::width).max().unwrap_or(0);
                        let extra = usize::from(cell.note.is_some()) * 2
                            + usize::from(cell.has_dropdown()) * 3;
                        // Give short single-line values/headers enough room for padding + badges
                        non_empty_widths.push(line_w + 3 + extra);
                    }
                }
            }

            if non_empty_widths.is_empty() {
                *slot = header_w.max(8);
                continue;
            }

            populated_cols.push(c);
            non_empty_widths.sort_unstable();
            let p85_idx = ((non_empty_widths.len() - 1) * 85) / 100;
            let p85_w = non_empty_widths[p85_idx];
            // Preserve short column headers/values & dropdown pills (<= 20 cols) without truncation
            let short_max = non_empty_widths
                .iter()
                .copied()
                .filter(|&w| w <= 20)
                .max()
                .unwrap_or(0);

            let density = non_empty_widths.len() as f32 / sample_rows.max(1) as f32;
            let base_cap = if density < 0.30 {
                20usize
            } else {
                (viewport_width / 3).clamp(18, 42)
            };
            *slot = p85_w.max(short_max).max(header_w).clamp(6, base_cap);
        }

        // Proportional viewport fitting when <= 12 populated visible columns exist:
        // lock compact token columns (<= 15) and distribute/shrink remaining space cleanly!
        let visible_pop: Vec<usize> = populated_cols
            .into_iter()
            .filter(|&c| !self.col_width_overrides.contains_key(&c) && widths[c] > 0)
            .collect();
        if !visible_pop.is_empty() && visible_pop.len() <= 12 && viewport_width > 24 {
            let separators = visible_pop.len();
            let avail = viewport_width.saturating_sub(separators);
            let sum_all: usize = visible_pop.iter().map(|&c| widths[c]).sum();
            if sum_all > avail {
                // Shrink wider columns (> 15) proportionally first, keeping compact token cols intact
                let locked_sum: usize = visible_pop
                    .iter()
                    .filter(|&&c| widths[c] <= 15)
                    .map(|&c| widths[c])
                    .sum();
                let flex_cols: Vec<usize> = visible_pop
                    .iter()
                    .copied()
                    .filter(|&c| widths[c] > 15)
                    .collect();
                let flex_sum: usize = flex_cols.iter().map(|&c| widths[c]).sum();
                if !flex_cols.is_empty() && avail > locked_sum + flex_cols.len() * 8 {
                    let flex_avail = avail - locked_sum;
                    for &c in &flex_cols {
                        widths[c] = ((widths[c] * flex_avail) / flex_sum.max(1)).clamp(8, 42);
                    }
                }
            }
        }

        widths
    }

    /// Find all `(row, col)` cells matching a case-insensitive substring query across display
    /// values, raw formulas/editable values, AND cell notes!
    pub fn search_cells(&self, query: &str) -> Vec<(usize, usize)> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for (r_idx, row) in self.rows.iter().enumerate() {
            if self.is_row_hidden(r_idx) {
                continue;
            }
            for (c_idx, cell) in row.iter().enumerate() {
                if self.is_col_hidden(c_idx) {
                    continue;
                }
                let hit = cell.display_value().to_ascii_lowercase().contains(&needle)
                    || cell.editable_value().to_ascii_lowercase().contains(&needle)
                    || cell
                        .note
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&needle));
                if hit {
                    matches.push((r_idx, c_idx));
                }
            }
        }
        matches
    }

    /// Compute merge-aware aggregate statistics for a Visual selection range.
    pub fn compute_selection_stats(
        &self,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
    ) -> SelectionStats {
        let mut seen_anchors: HashSet<(usize, usize)> = HashSet::new();
        let mut stats = SelectionStats {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            ..Default::default()
        };
        for r in r1..=r2 {
            if self.is_row_hidden(r) {
                continue;
            }
            for c in c1..=c2 {
                if self.is_col_hidden(c) {
                    continue;
                }
                let anchor = self.anchor_of(r, c);
                if !seen_anchors.insert(anchor) {
                    continue;
                }
                stats.total_cells += 1;
                if let Some(cell) = self.cell(anchor.0, anchor.1) {
                    if !cell.is_empty() {
                        stats.non_empty += 1;
                    }
                    let num_opt = cell
                        .effective_value
                        .as_ref()
                        .and_then(|v| v.number_value)
                        .or_else(|| {
                            cell.user_entered_value
                                .as_ref()
                                .and_then(|v| v.number_value)
                        });
                    if let Some(n) = num_opt {
                        stats.numeric_count += 1;
                        stats.sum += n;
                        stats.min = stats.min.min(n);
                        stats.max = stats.max.max(n);
                    }
                }
            }
        }
        if stats.numeric_count == 0 {
            stats.min = 0.0;
            stats.max = 0.0;
        }
        stats
    }

    pub fn needs_more_rows(&self, target_row: usize) -> bool {
        self.loaded_rows < self.total_rows && target_row + 60 >= self.loaded_rows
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
    fn incremental_chunk_merges_autofits_searches_notes_and_stats() {
        let mut grid = WorksheetGrid::from_payload(&SheetPayload {
            properties: SheetProperties {
                sheet_id: 0,
                title: "Budget".into(),
                index: 0,
                hidden: false,
                grid_properties: crate::model::sheet::GridProperties {
                    row_count: 1000,
                    column_count: 4,
                    frozen_row_count: 1,
                    frozen_column_count: 1,
                },
                tab_color: None,
                tab_color_style: None,
            },
            data: vec![],
            merges: vec![],
            basic_filter: None,
            charts: vec![],
        });

        grid.apply_grid_data(&GridData {
            start_row: 0,
            start_column: 0,
            row_data: vec![
                RowData {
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
                            note: Some("Approved by CFO".into()),
                            ..Default::default()
                        },
                    ],
                },
                RowData {
                    values: vec![
                        CellData {
                            formatted_value: Some("Infra".into()),
                            ..Default::default()
                        },
                        CellData {
                            formatted_value: Some("$80,000".into()),
                            effective_value: Some(ExtendedValue {
                                number_value: Some(80000.0),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    ],
                },
            ],
            row_metadata: vec![],
            column_metadata: vec![],
        });

        assert_eq!(grid.loaded_rows, 2);
        assert_eq!(grid.display_value(0, 0), "Department");
        assert!(grid.needs_more_rows(0));
        assert_eq!(grid.search_cells("cfo"), vec![(0, 1)]);

        let stats = grid.compute_selection_stats(0, 1, 1, 1);
        assert_eq!(stats.numeric_count, 2);
        assert!((stats.sum - 200000.0).abs() < 1e-6);
        assert!((stats.min - 80000.0).abs() < 1e-6);
        assert!((stats.max - 120000.0).abs() < 1e-6);
    }

    #[test]
    fn apply_grid_data_for_range_advances_loaded_rows_on_sparse_tail() {
        let mut grid = WorksheetGrid::from_payload(&SheetPayload {
            properties: SheetProperties {
                sheet_id: 1,
                title: "Sparse".into(),
                index: 0,
                hidden: false,
                grid_properties: crate::model::sheet::GridProperties {
                    row_count: 1000,
                    column_count: 5,
                    frozen_row_count: 0,
                    frozen_column_count: 0,
                },
                tab_color: None,
                tab_color_style: None,
            },
            data: vec![],
            merges: vec![],
            basic_filter: None,
            charts: vec![],
        });

        // Simulate Sheets API omitting trailing blank rows (start_row=0, only 3 populated rows
        // returned for requested [1..=500]).
        grid.apply_grid_data_for_range(
            &GridData {
                start_row: 0,
                start_column: 0,
                row_data: vec![RowData::default(); 3],
                row_metadata: vec![],
                column_metadata: vec![],
            },
            Some(500),
        );
        assert_eq!(grid.loaded_rows, 500);
        assert!(!grid.needs_more_rows(400));
        assert!(grid.needs_more_rows(450));

        // Second chunk [501..=1000] returns empty `row_data` (all blank tail) — still advances to 1000!
        grid.apply_grid_data_for_range(
            &GridData {
                start_row: 500,
                start_column: 0,
                row_data: vec![],
                row_metadata: vec![],
                column_metadata: vec![],
            },
            Some(1000),
        );
        assert_eq!(grid.loaded_rows, 1000);
        assert!(!grid.needs_more_rows(999));
    }
}
