//! Official Google Docs API v1 async client (`documents.get` & `documents.batchUpdate`).

use anyhow::{Context, Result};
use dash_auth::TokenManager;
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::format_google_api_error;
use crate::model::doc::GoogleDocument;

const DOCS_API_BASE: &str = "https://docs.googleapis.com/v1";

#[derive(Debug, Clone)]
pub struct DocsClient {
    http: reqwest::Client,
    tokens: TokenManager,
}

/// Outcome of `documents.batchUpdate`, including the updated `revision_id` when returned.
#[derive(Debug, Clone)]
pub struct DocsBatchUpdateResult {
    pub document_id: String,
    pub revision_id: Option<String>,
}

/// Error classifying whether a `batchUpdate` failed due to a `targetRevisionId` conflict.
#[derive(Debug)]
pub enum DocsWriteError {
    RevisionConflict(String),
    Other(anyhow::Error),
}

impl std::fmt::Display for DocsWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RevisionConflict(msg) => write!(f, "Revision conflict: {msg}"),
            Self::Other(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for DocsWriteError {}

impl DocsClient {
    pub fn new(http: reqwest::Client, tokens: TokenManager) -> Self {
        Self { http, tokens }
    }

    async fn bearer(&self) -> Result<String> {
        let token = self.tokens.access_token().await?;
        Ok(format!("Bearer {token}"))
    }

    /// Lightweight revision probe: `GET /v1/documents/{documentId}?fields=revisionId` (~40 bytes).
    ///
    /// Used to verify whether a locally cached document is already in sync with Google Docs
    /// before downloading the full multi-megabyte document payload.
    pub async fn get_revision_id(&self, document_id: &str) -> Result<Option<String>> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DOCS_API_BASE}/documents/{document_id}"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", "revisionId")])
            .send()
            .await
            .context("Docs documents.get revisionId probe failed")?;

        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .context("failed to read Docs revisionId response")?;
        if !status.is_success() {
            let body = String::from_utf8_lossy(&bytes);
            return Err(format_google_api_error("Docs", status, &body));
        }

        let parsed: ApiRevisionProbe = serde_json::from_slice(&bytes)
            .context("failed to parse Google Docs revisionId response")?;
        Ok(parsed.revision_id)
    }

    /// `GET /v1/documents/{documentId}?includeTabsContent=true&suggestionsViewMode=SUGGESTIONS_INLINE&fields=...`
    ///
    /// Projects only the fields used by `GoogleDocument` (omitting unused top-level style/header
    /// metadata) while preserving arbitrarily nested `tabs`/`childTabs`. Returns
    /// `(parsed_document, raw_json_bytes)` so the caller can persist raw JSON directly to cache.
    pub async fn get_document(&self, document_id: &str) -> Result<(GoogleDocument, Vec<u8>)> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DOCS_API_BASE}/documents/{document_id}"))
            .header(AUTHORIZATION, auth)
            .query(&[
                ("includeTabsContent", "true"),
                ("suggestionsViewMode", "SUGGESTIONS_INLINE"),
                (
                    "fields",
                    "documentId,title,revisionId,body,lists,inlineObjects,footnotes,tabs",
                ),
            ])
            .send()
            .await
            .context("Docs documents.get request failed")?;

        let status = resp.status();
        let bytes = resp.bytes().await.context("failed to read Docs response")?;
        if !status.is_success() {
            let body = String::from_utf8_lossy(&bytes);
            return Err(format_google_api_error("Docs", status, &body));
        }

        let doc: GoogleDocument =
            serde_json::from_slice(&bytes).context("failed to parse Google Docs v1 document")?;
        Ok((doc, bytes.to_vec()))
    }

    /// `POST /v1/documents/{documentId}:batchUpdate` using Direct mode with optional
    /// `writeControl.targetRevisionId` for safe optimistic concurrency.
    pub async fn batch_update(
        &self,
        document_id: &str,
        target_revision_id: Option<&str>,
        requests: Vec<Value>,
    ) -> std::result::Result<DocsBatchUpdateResult, DocsWriteError> {
        if requests.is_empty() {
            return Ok(DocsBatchUpdateResult {
                document_id: document_id.to_string(),
                revision_id: target_revision_id.map(str::to_string),
            });
        }
        let auth = self.bearer().await.map_err(DocsWriteError::Other)?;
        let mut payload = json!({ "requests": requests });
        if let Some(rev) = target_revision_id.filter(|s| !s.is_empty()) {
            payload["writeControl"] = json!({ "targetRevisionId": rev });
        }

        let resp = self
            .http
            .post(format!(
                "{DOCS_API_BASE}/documents/{document_id}:batchUpdate"
            ))
            .header(AUTHORIZATION, auth)
            .json(&payload)
            .send()
            .await
            .context("Docs documents.batchUpdate request failed")
            .map_err(DocsWriteError::Other)?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let lower = body.to_ascii_lowercase();
            if status.as_u16() == 409
                || (status.as_u16() == 400
                    && (lower.contains("revision") || lower.contains("targetrevisionid")))
            {
                return Err(DocsWriteError::RevisionConflict(
                    format_google_api_error("Docs", status, &body).to_string(),
                ));
            }
            return Err(DocsWriteError::Other(format_google_api_error(
                "Docs", status, &body,
            )));
        }

        let parsed: ApiBatchUpdateResp =
            serde_json::from_str(&body).unwrap_or(ApiBatchUpdateResp {
                document_id: document_id.to_string(),
                write_control: None,
            });
        Ok(DocsBatchUpdateResult {
            document_id: parsed.document_id,
            revision_id: parsed.write_control.and_then(|w| w.required_revision_id),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiRevisionProbe {
    #[serde(default)]
    revision_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiBatchUpdateResp {
    #[serde(default)]
    document_id: String,
    #[serde(default)]
    write_control: Option<ApiWriteControlResp>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiWriteControlResp {
    #[serde(default)]
    required_revision_id: Option<String>,
}
