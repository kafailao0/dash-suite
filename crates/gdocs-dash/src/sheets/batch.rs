//! Google Sheets API v4 mutation batching (`values:batchUpdate` and `spreadsheets.batchUpdate`)
//! for cells, notes, rows, columns, merges, and worksheet tabs.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::sheets::a1::format_sheet_range_a1;

/// Value-range entry `(A1_range, 2D_row_values)` for `spreadsheets.values.batchUpdate`.
pub type SheetValueRange = (String, Vec<Vec<String>>);

/// Pending value & structural edits queued for debounced auto-save or immediate `Ctrl+S` flush.
#[derive(Debug, Clone, Default)]
pub struct SheetPendingBatch {
    /// `(sheet_title, row, col) -> new raw value (formula or literal string)`
    pub cell_values: BTreeMap<(String, usize, usize), String>,
    /// Official `spreadsheets.batchUpdate` structural / note / tab requests in chronological order.
    pub struct_requests: Vec<Value>,
}

impl SheetPendingBatch {
    pub fn is_empty(&self) -> bool {
        self.cell_values.is_empty() && self.struct_requests.is_empty()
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
    }

    pub fn queue_add_sheet(&mut self, title: &str) {
        self.struct_requests.push(json!({
            "addSheet": {
                "properties": {
                    "title": title
                }
            }
        }));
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
    }

    pub fn queue_delete_sheet(&mut self, sheet_id: i64) {
        self.struct_requests.push(json!({
            "deleteSheet": {
                "sheetId": sheet_id
            }
        }));
    }

    /// Drain into `(value_ranges_for_values_batchUpdate, struct_requests_for_batchUpdate)`.
    pub fn drain(&mut self) -> (Vec<SheetValueRange>, Vec<Value>) {
        let values = std::mem::take(&mut self.cell_values)
            .into_iter()
            .map(|((sheet_title, r, c), val)| {
                let range = format_sheet_range_a1(&sheet_title, r, c, r, c);
                (range, vec![vec![val]])
            })
            .collect();
        let structs = std::mem::take(&mut self.struct_requests);
        (values, structs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_cell_values_and_structural_requests() {
        let mut batch = SheetPendingBatch::default();
        batch.queue_cell_value("Q1 Budget", 1, 2, "=SUM(C2:C5)");
        batch.queue_cell_value("Q1 Budget", 1, 2, "=SUM(C2:C6)"); // coalesces same cell!
        batch.queue_insert_row(42, 3);
        batch.queue_merge(42, 0, 0, 0, 2);

        let (vals, structs) = batch.drain();
        assert_eq!(vals.len(), 1);
        assert_eq!(vals[0].0, "'Q1 Budget'!C2");
        assert_eq!(vals[0].1, vec![vec!["=SUM(C2:C6)".to_string()]]);
        assert_eq!(structs.len(), 2);
        assert!(batch.is_empty());
    }
}
