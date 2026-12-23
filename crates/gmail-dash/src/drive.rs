use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::auth::{TokenManager, SCOPE_DRIVE};

const DRIVE_FILES_BASE_URL: &str = "https://www.googleapis.com/drive/v3/files";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveActionResult {
    Disabled,
    Replied { reply_id: String },
    Resolved { reply_id: String },
}

#[derive(Debug, Deserialize)]
struct ReplyResponse {
    #[serde(default)]
    id: String,
}

/// Optional Google Drive API v3 adapter for replying to or resolving Docs/Sheets comments.
#[derive(Debug, Clone)]
pub struct DriveClient {
    http: reqwest::Client,
    tokens: TokenManager,
    enabled: bool,
}

impl DriveClient {
    pub fn new(tokens: TokenManager, enabled: bool) -> Self {
        Self {
            http: reqwest::Client::new(),
            tokens,
            enabled,
        }
    }

    pub async fn is_available(&self) -> bool {
        self.enabled && self.tokens.has_scope(SCOPE_DRIVE).await
    }

    pub async fn reply_to_comment(
        &self,
        file_id: &str,
        comment_id: &str,
        content: &str,
    ) -> Result<DriveActionResult> {
        if !self.is_available().await {
            return Ok(DriveActionResult::Disabled);
        }

        let mut url = Url::parse(&format!(
            "{DRIVE_FILES_BASE_URL}/{file_id}/comments/{comment_id}/replies"
        ))?;
        url.query_pairs_mut().append_pair("fields", "id,content");

        let token = self.tokens.access_token().await?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(token)
            .json(&json!({ "content": content }))
            .send()
            .await
            .context("Google Drive comment reply failed")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("Drive reply failed ({status}): {text}");
        }

        let parsed: ReplyResponse = resp
            .json()
            .await
            .context("failed to decode Drive reply response")?;
        Ok(DriveActionResult::Replied {
            reply_id: parsed.id,
        })
    }

    pub async fn resolve_comment(
        &self,
        file_id: &str,
        comment_id: &str,
        content: Option<&str>,
    ) -> Result<DriveActionResult> {
        if !self.is_available().await {
            return Ok(DriveActionResult::Disabled);
        }

        let mut url = Url::parse(&format!(
            "{DRIVE_FILES_BASE_URL}/{file_id}/comments/{comment_id}/replies"
        ))?;
        url.query_pairs_mut()
            .append_pair("fields", "id,action,content");

        let mut payload = json!({ "action": "resolve" });
        if let Some(text) = content.map(str::trim).filter(|s| !s.is_empty()) {
            payload["content"] = json!(text);
        }

        let token = self.tokens.access_token().await?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .context("Google Drive comment resolve failed")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("Drive resolve comment failed ({status}): {text}");
        }

        let parsed: ReplyResponse = resp
            .json()
            .await
            .context("failed to decode Drive resolve response")?;
        Ok(DriveActionResult::Resolved {
            reply_id: parsed.id,
        })
    }
}
