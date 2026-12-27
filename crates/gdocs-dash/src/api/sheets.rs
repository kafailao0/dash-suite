//! Official Google Sheets API v4 async client (`spreadsheets.get`, chunked grid loading,
//! `values:batchUpdate`, and `spreadsheets.batchUpdate`).

use anyhow::{Context, Result};
use dash_auth::TokenManager;
use reqwest::header::AUTHORIZATION;
use serde_json::{json, Value};

use crate::api::format_google_api_error;
use crate::model::sheet::{GoogleSpreadsheet, GridData};

const SHEETS_API_BASE: &str = "https://sheets.googleapis.com/v4";

const META_FIELDS: &str = "spreadsheetId,properties(title,locale,timeZone),sheets(properties(sheetId,title,index,hidden,gridProperties(rowCount,columnCount,frozenRowCount,frozenColumnCount),tabColor,tabColorStyle),merges,basicFilter.range,charts(chartId,spec.title))";
const CHUNK_FIELDS: &str = "spreadsheetId,sheets(properties(sheetId,title),data(startRow,startColumn,rowData(values(userEnteredValue,effectiveValue,formattedValue,effectiveFormat(backgroundColor,backgroundColorStyle,textFormat(foregroundColorStyle,foregroundColor,bold,italic,underline,strikethrough,link),horizontalAlignment,wrapStrategy,borders(top.style,bottom.style,left.style,right.style)),note,hyperlink,dataValidation,chipRuns,textFormatRuns)),rowMetadata(pixelSize,hiddenByUser,hiddenByFilter),columnMetadata(pixelSize,hiddenByUser,hiddenByFilter)))";

#[derive(Debug, Clone)]
pub struct SheetsClient {
    http: reqwest::Client,
    tokens: TokenManager,
}

impl SheetsClient {
    pub fn new(http: reqwest::Client, tokens: TokenManager) -> Self {
        Self { http, tokens }
    }

    async fn bearer(&self) -> Result<String> {
        let token = self.tokens.access_token().await?;
        Ok(format!("Bearer {token}"))
    }

    /// Fetch spreadsheet metadata + initial grid chunk for the target `gid` (or first tab) for fast open.
    pub async fn get_spreadsheet_initial(
        &self,
        spreadsheet_id: &str,
        initial_rows: usize,
        target_gid: Option<i64>,
    ) -> Result<(GoogleSpreadsheet, Vec<u8>)> {
        let auth = self.bearer().await?;

        // Step 1: fetch full metadata (all sheet tabs, frozen headers, merges)
        let meta_resp = self
            .http
            .get(format!("{SHEETS_API_BASE}/spreadsheets/{spreadsheet_id}"))
            .header(AUTHORIZATION, &auth)
            .query(&[("fields", META_FIELDS)])
            .send()
            .await
            .context("Sheets spreadsheets.get metadata request failed")?;

        let status = meta_resp.status();
        let meta_bytes = meta_resp.bytes().await.unwrap_or_default();
        if !status.is_success() {
            let body = String::from_utf8_lossy(&meta_bytes);
            return Err(format_google_api_error("Sheets", status, &body));
        }

        let mut sheet: GoogleSpreadsheet = serde_json::from_slice(&meta_bytes)
            .context("failed to parse Google Sheets metadata")?;

        // Step 2: fetch initial row chunk for the requested target tab (or first sheet)
        let target_idx = target_gid
            .and_then(|gid| {
                sheet
                    .sheets
                    .iter()
                    .position(|s| s.properties.sheet_id == gid)
            })
            .unwrap_or(0);
        if let Some(target_sheet) = sheet.sheets.get_mut(target_idx) {
            let max_row = target_sheet
                .properties
                .grid_properties
                .row_count
                .min(initial_rows)
                .max(1);
            let max_col = target_sheet
                .properties
                .grid_properties
                .column_count
                .clamp(1, 80);
            if let Ok(grid_data) = self
                .get_sheet_chunk(
                    spreadsheet_id,
                    &target_sheet.properties.title,
                    1,
                    max_row,
                    max_col,
                )
                .await
            {
                target_sheet.data = vec![grid_data];
            }
        }

        let cached_bytes = serde_json::to_vec(&sheet).unwrap_or_default();
        Ok((sheet, cached_bytes))
    }

    /// Fetch a chunk of rows `[start_row_1based..=end_row_1based]` with grid data, formulas,
    /// formatting, notes, and column pixel widths.
    pub async fn get_sheet_chunk(
        &self,
        spreadsheet_id: &str,
        sheet_title: &str,
        start_row_1based: usize,
        end_row_1based: usize,
        max_cols: usize,
    ) -> Result<GridData> {
        let auth = self.bearer().await?;
        let end_col_letter = crate::sheets::a1::col_index_to_letters(max_cols.saturating_sub(1));
        let escaped_title = sheet_title.replace('\'', "''");
        let range =
            format!("'{escaped_title}'!A{start_row_1based}:{end_col_letter}{end_row_1based}");

        let resp = self
            .http
            .get(format!("{SHEETS_API_BASE}/spreadsheets/{spreadsheet_id}"))
            .header(AUTHORIZATION, auth)
            .query(&[
                ("ranges", range.as_str()),
                ("includeGridData", "true"),
                ("fields", CHUNK_FIELDS),
            ])
            .send()
            .await
            .context("Sheets chunk spreadsheets.get request failed")?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Sheets", status, &body));
        }
        let parsed: GoogleSpreadsheet =
            serde_json::from_str(&body).context("failed to parse Sheets grid chunk")?;
        Ok(parsed
            .sheets
            .into_iter()
            .next()
            .and_then(|s| s.data.into_iter().next())
            .unwrap_or_default())
    }

    /// `POST /v4/spreadsheets/{spreadsheetId}:batchUpdate`
    pub async fn batch_update(&self, spreadsheet_id: &str, requests: Vec<Value>) -> Result<Value> {
        if requests.is_empty() {
            return Ok(json!({}));
        }
        let auth = self.bearer().await?;
        let resp = self
            .http
            .post(format!(
                "{SHEETS_API_BASE}/spreadsheets/{spreadsheet_id}:batchUpdate"
            ))
            .header(AUTHORIZATION, auth)
            .json(&json!({ "requests": requests }))
            .send()
            .await
            .context("Sheets spreadsheets.batchUpdate request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Sheets", status, &body));
        }
        Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!({})))
    }

    /// `POST /v4/spreadsheets/{spreadsheetId}/values:batchUpdate` using `USER_ENTERED`
    /// so formulas (`=SUM(...)`) and numeric/date inputs evaluate natively in Google Sheets.
    pub async fn values_batch_update(
        &self,
        spreadsheet_id: &str,
        value_ranges: Vec<(String, Vec<Vec<String>>)>,
    ) -> Result<()> {
        if value_ranges.is_empty() {
            return Ok(());
        }
        let auth = self.bearer().await?;
        let data: Vec<Value> = value_ranges
            .into_iter()
            .map(|(range, values)| {
                json!({
                    "range": range,
                    "majorDimension": "ROWS",
                    "values": values,
                })
            })
            .collect();
        let resp = self
            .http
            .post(format!(
                "{SHEETS_API_BASE}/spreadsheets/{spreadsheet_id}/values:batchUpdate"
            ))
            .header(AUTHORIZATION, auth)
            .json(&json!({
                "valueInputOption": "USER_ENTERED",
                "data": data,
            }))
            .send()
            .await
            .context("Sheets values:batchUpdate request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Sheets", status, &body));
        }
        Ok(())
    }
}
