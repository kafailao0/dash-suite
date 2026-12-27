//! Google Sheets API v4 mutation batching (`values:batchUpdate` and `spreadsheets.batchUpdate`)
//! for cells, notes, formatting, hyperlinks, sorting, freezing, rows, columns, merges, and tabs.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::model::doc::RgbColor;
use crate::sheets::a1::format_sheet_range_a1;

/// Value-range entry `(A1_range, 2D_row_values)` for `spreadsheets.values.batchUpdate`.
pub type SheetValueRange = (String, Vec<Vec<String>>);

/// Pending value & structural edits queued for debounced auto-save or immediate `Ctrl+S` flush.
#[derive(Debug, Clone, Default)]
pub struct SheetPendingBatch {
    /// `(sheet_title, row, col) -> new raw value (formula or literal string)`
    pub cell_values: BTreeMap<(String, usize, usize), String>,
    /// Official `spreadsheets.batchUpdate` structural / format / sort / freeze / note / tab requests.
    pub struct_requests: Vec<Value>,
    /// Whether any queued structural/sort op requires refreshing grid data after save.
    pub structural_reload: bool,
}

impl SheetPendingBatch {
    pub fn is_empty(&self) -> bool {
        self.cell_values.is_empty() && self.struct_requests.is_empty()
    }

    pub fn op_count(&self) -> usize {
        self.cell_values.len() + self.struct_requests.len()
    }

    /// True if any queued value is a formula (`=...`) or any structural/sort op is present,
    /// so we auto-refresh evaluated cell values from Sheets API after flushing.
    pub fn needs_reload(&self) -> bool {
        self.structural_reload || self.cell_values.values().any(|v| v.starts_with('='))
    }

    /// Merge another batch (e.g., a failed batch being re-queued ahead of newer edits).
    pub fn merge_from(&mut self, other: SheetPendingBatch) {
        for (k, v) in other.cell_values {
            self.cell_values.entry(k).or_insert(v);
        }
        let mut combined = other.struct_requests;
        combined.append(&mut self.struct_requests);
        self.struct_requests = combined;
        self.structural_reload |= other.structural_reload;
    }

    pub fn queue_cell_value(
        &mut self,
        sheet_title: impl Into<String>,
        row: usize,
        col: usize,
        raw_value: impl Into<String>,
    ) {
        self.cell_values
            .insert((sheet_title.into(), row, col), raw_value.into());
    }

    pub fn queue_cell_note(&mut self, sheet_id: i64, row: usize, col: usize, note: &str) {
        self.struct_requests.push(json!({
            "updateCells": {
                "rows": [{ "values": [{ "note": note }] }],
                "fields": "note",
                "range": {
                    "sheetId": sheet_id,
                    "startRowIndex": row,
                    "endRowIndex": row + 1,
                    "startColumnIndex": col,
                    "endColumnIndex": col + 1,
                }
            }
        }));
    }

    /// Update a cell's hyperlink & display text with granular field mask (preserves other styles!).
    pub fn queue_cell_hyperlink(
        &mut self,
        sheet_id: i64,
        row: usize,
        col: usize,
        text: &str,
        url: Option<&str>,
    ) {
        let mut text_format = serde_json::Map::new();
        if let Some(u) = url {
            text_format.insert("link".into(), json!({ "uri": u }));
        }
        self.struct_requests.push(json!({
            "updateCells": {
                "rows": [{
                    "values": [{
                        "userEnteredValue": { "stringValue": text },
                        "userEnteredFormat": {
                            "textFormat": Value::Object(text_format)
                        }
                    }]
                }],
                "fields": "userEnteredValue.stringValue,userEnteredFormat.textFormat.link",
                "range": {
                    "sheetId": sheet_id,
                    "startRowIndex": row,
                    "endRowIndex": row + 1,
                    "startColumnIndex": col,
                    "endColumnIndex": col + 1,
                }
            }
        }));
        self.structural_reload = true;
    }

    /// Apply granular `repeatCell` formatting over `[r1..=r2, c1..=c2]` without clobbering
    /// untouched styles or links!
    #[allow(clippy::too_many_arguments)]
    pub fn queue_repeat_cell_format(
        &mut self,
        sheet_id: i64,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
        user_entered_format: Value,
        fields: &str,
    ) {
        self.struct_requests.push(json!({
            "repeatCell": {
                "range": {
                    "sheetId": sheet_id,
                    "startRowIndex": r1,
                    "endRowIndex": r2 + 1,
                    "startColumnIndex": c1,
                    "endColumnIndex": c2 + 1,
                },
                "cell": {
                    "userEnteredFormat": user_entered_format
                },
                "fields": fields,
            }
        }));
    }

    pub fn queue_cell_bg_color(
        &mut self,
        sheet_id: i64,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
        rgb: Option<RgbColor>,
    ) {
        let bg = match rgb {
            Some(c) => json!({
                "backgroundColor": { "red": c.red, "green": c.green, "blue": c.blue },
                "backgroundColorStyle": { "rgbColor": { "red": c.red, "green": c.green, "blue": c.blue } }
            }),
            None => json!({
                "backgroundColor": { "red": 1.0, "green": 1.0, "blue": 1.0 },
                "backgroundColorStyle": { "rgbColor": { "red": 1.0, "green": 1.0, "blue": 1.0 } }
            }),
        };
        self.queue_repeat_cell_format(
            sheet_id,
            r1,
            c1,
            r2,
            c2,
            bg,
            "userEnteredFormat.backgroundColor,userEnteredFormat.backgroundColorStyle",
        );
    }

    pub fn queue_insert_row(&mut self, sheet_id: i64, row_index: usize) {
        self.struct_requests.push(json!({
            "insertDimension": {
                "range": {
                    "sheetId": sheet_id,
                    "dimension": "ROWS",
                    "startIndex": row_index,
                    "endIndex": row_index + 1,
                },
                "inheritFromBefore": row_index > 0
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_delete_row(&mut self, sheet_id: i64, row_index: usize) {
        self.struct_requests.push(json!({
            "deleteDimension": {
                "range": {
                    "sheetId": sheet_id,
                    "dimension": "ROWS",
                    "startIndex": row_index,
                    "endIndex": row_index + 1,
                }
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_insert_col(&mut self, sheet_id: i64, col_index: usize) {
        self.struct_requests.push(json!({
            "insertDimension": {
                "range": {
                    "sheetId": sheet_id,
                    "dimension": "COLUMNS",
                    "startIndex": col_index,
                    "endIndex": col_index + 1,
                },
                "inheritFromBefore": col_index > 0
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_delete_col(&mut self, sheet_id: i64, col_index: usize) {
        self.struct_requests.push(json!({
            "deleteDimension": {
                "range": {
                    "sheetId": sheet_id,
                    "dimension": "COLUMNS",
                    "startIndex": col_index,
                    "endIndex": col_index + 1,
                }
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_merge(&mut self, sheet_id: i64, r1: usize, c1: usize, r2: usize, c2: usize) {
        self.struct_requests.push(json!({
            "mergeCells": {
                "range": {
                    "sheetId": sheet_id,
                    "startRowIndex": r1,
                    "endRowIndex": r2 + 1,
                    "startColumnIndex": c1,
                    "endColumnIndex": c2 + 1,
                },
                "mergeType": "MERGE_ALL"
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_unmerge(&mut self, sheet_id: i64, r1: usize, c1: usize, r2: usize, c2: usize) {
        self.struct_requests.push(json!({
            "unmergeCells": {
                "range": {
                    "sheetId": sheet_id,
                    "startRowIndex": r1,
                    "endRowIndex": r2 + 1,
                    "startColumnIndex": c1,
                    "endColumnIndex": c2 + 1,
                }
            }
        }));
        self.structural_reload = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn queue_sort_range(
        &mut self,
        sheet_id: i64,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
        sort_col_idx: usize,
        ascending: bool,
    ) {
        self.struct_requests.push(json!({
            "sortRange": {
                "range": {
                    "sheetId": sheet_id,
                    "startRowIndex": r1,
                    "endRowIndex": r2 + 1,
                    "startColumnIndex": c1,
                    "endColumnIndex": c2 + 1,
                },
                "sortSpecs": [{
                    "dimensionIndex": sort_col_idx,
                    "sortOrder": if ascending { "ASCENDING" } else { "DESCENDING" }
                }]
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_freeze(&mut self, sheet_id: i64, frozen_rows: usize, frozen_cols: usize) {
        self.struct_requests.push(json!({
            "updateSheetProperties": {
                "properties": {
                    "sheetId": sheet_id,
                    "gridProperties": {
                        "frozenRowCount": frozen_rows,
                        "frozenColumnCount": frozen_cols,
                    }
                },
                "fields": "gridProperties.frozenRowCount,gridProperties.frozenColumnCount"
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_add_sheet(&mut self, title: &str) {
        self.struct_requests.push(json!({
            "addSheet": {
                "properties": {
                    "title": title
                }
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_rename_sheet(&mut self, sheet_id: i64, new_title: &str) {
        self.struct_requests.push(json!({
            "updateSheetProperties": {
                "properties": {
                    "sheetId": sheet_id,
                    "title": new_title
                },
                "fields": "title"
            }
        }));
        self.structural_reload = true;
    }

    pub fn queue_delete_sheet(&mut self, sheet_id: i64) {
        self.struct_requests.push(json!({
            "deleteSheet": {
                "sheetId": sheet_id
            }
        }));
        self.structural_reload = true;
    }

    /// Materialize `(value_ranges, struct_requests)` WITHOUT mutating `self` (so failed HTTP saves
    /// never lose queued edits!).
    pub fn to_api_payload(&self) -> (Vec<SheetValueRange>, Vec<Value>) {
        let values = self
            .cell_values
            .iter()
            .map(|((sheet_title, r, c), val)| {
                let range = format_sheet_range_a1(sheet_title, *r, *c, *r, *c);
                (range, vec![vec![val.clone()]])
            })
            .collect();
        (values, self.struct_requests.clone())
    }

    /// Take the entire batch for flushing (returning it so callers can restore on error).
    pub fn take_all(&mut self) -> Self {
        std::mem::take(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_cell_values_formulas_and_structural_requests() {
        let mut batch = SheetPendingBatch::default();
        batch.queue_cell_value("Q1 Budget", 1, 2, "=SUM(C2:C5)");
        batch.queue_cell_value("Q1 Budget", 1, 2, "=SUM(C2:C6)"); // coalesces same cell!
        assert!(batch.needs_reload()); // formula triggers recalculation reload!

        batch.queue_insert_row(42, 3);
        batch.queue_sort_range(42, 1, 0, 10, 4, 2, false);
        batch.queue_freeze(42, 1, 1);

        let snap = batch.take_all();
        let (vals, structs) = snap.to_api_payload();
        assert_eq!(vals.len(), 1);
        assert_eq!(vals[0].0, "'Q1 Budget'!C2");
        assert_eq!(vals[0].1, vec![vec!["=SUM(C2:C6)".to_string()]]);
        assert_eq!(structs.len(), 3);
        assert!(batch.is_empty());
    }
}
