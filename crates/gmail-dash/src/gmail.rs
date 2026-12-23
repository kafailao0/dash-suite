use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use rand::Rng;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use url::Url;

use crate::auth::TokenManager;

const DEFAULT_GMAIL_BASE_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const DEFAULT_MAX_CONCURRENCY: usize = 4;
const MAX_RETRIES: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadFormat {
    Full,
    Metadata,
    Minimal,
}

impl ThreadFormat {
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Metadata => "metadata",
            Self::Minimal => "minimal",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub email_address: String,
    #[serde(default)]
    pub messages_total: u64,
    #[serde(default)]
    pub threads_total: u64,
    #[serde(default)]
    pub history_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Label {
    pub id: String,
    pub name: String,
    #[serde(rename = "type", default)]
    pub label_type: Option<String>,
    #[serde(default)]
    pub messages_total: Option<u64>,
    #[serde(default)]
    pub messages_unread: Option<u64>,
    #[serde(default)]
    pub threads_total: Option<u64>,
    #[serde(default)]
    pub threads_unread: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LabelListResponse {
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListResponse {
    #[serde(default)]
    pub threads: Vec<ThreadStub>,
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub result_size_estimate: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStub {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_clean_snippet")]
    pub snippet: String,
    #[serde(default)]
    pub history_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub history_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<Message>,
}

impl Thread {
    pub fn latest_message(&self) -> Option<&Message> {
        self.messages.last()
    }

    pub fn first_message(&self) -> Option<&Message> {
        self.messages.first()
    }

    pub fn subject(&self) -> &str {
        self.first_message()
            .map(Message::subject)
            .filter(|s| !s.is_empty())
            .or_else(|| self.latest_message().map(Message::subject))
            .unwrap_or("(no subject)")
    }

    pub fn is_unread(&self) -> bool {
        self.messages.iter().any(Message::is_unread)
    }

    pub fn is_starred(&self) -> bool {
        self.messages.iter().any(Message::is_starred)
    }

    pub fn has_draft(&self) -> bool {
        self.messages.iter().any(Message::is_draft)
    }

    pub fn snippet(&self) -> &str {
        self.latest_message()
            .map(|m| m.snippet.as_str())
            .unwrap_or("")
    }

    pub fn internal_date_ms(&self) -> i64 {
        self.latest_message()
            .and_then(|m| m.internal_date_ms())
            .unwrap_or(0)
    }

    pub fn all_label_ids(&self) -> Vec<String> {
        let mut labels = Vec::new();
        for msg in &self.messages {
            for label in &msg.label_ids {
                if !labels.contains(label) {
                    labels.push(label.clone());
                }
            }
        }
        labels
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub label_ids: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_clean_snippet")]
    pub snippet: String,
    #[serde(default)]
    pub history_id: Option<String>,
    #[serde(default)]
    pub internal_date: Option<String>,
    #[serde(default)]
    pub payload: Option<MessagePart>,
    #[serde(default)]
    pub size_estimate: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagePart {
    #[serde(default)]
    pub part_id: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub headers: Vec<Header>,
    #[serde(default)]
    pub body: Option<MessagePartBody>,
    #[serde(default)]
    pub parts: Vec<MessagePart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagePartBody {
    #[serde(default)]
    pub attachment_id: Option<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub filename: String,
    pub mime_type: String,
    pub size: u64,
    pub attachment_id: Option<String>,
    pub content_id: Option<String>,
    pub inline_data: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractedBodies {
    pub html: Option<String>,
    pub plain: Option<String>,
    pub calendar_ics: Option<String>,
    pub attachments: Vec<AttachmentMeta>,
}

impl Message {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.payload.as_ref().and_then(|p| {
            p.headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str())
        })
    }

    pub fn subject(&self) -> &str {
        self.header("Subject").unwrap_or("")
    }

    pub fn from(&self) -> &str {
        self.header("From").unwrap_or("")
    }

    pub fn to(&self) -> &str {
        self.header("To").unwrap_or("")
    }

    pub fn cc(&self) -> &str {
        self.header("Cc").unwrap_or("")
    }

    pub fn reply_to(&self) -> Option<&str> {
        self.header("Reply-To")
    }

    pub fn date_header(&self) -> &str {
        self.header("Date").unwrap_or("")
    }

    pub fn message_id_header(&self) -> Option<&str> {
        self.header("Message-ID")
            .or_else(|| self.header("Message-Id"))
    }

    pub fn references_header(&self) -> Option<&str> {
        self.header("References")
    }

    pub fn internal_date_ms(&self) -> Option<i64> {
        self.internal_date.as_deref()?.parse::<i64>().ok()
    }

    pub fn is_unread(&self) -> bool {
        self.label_ids.iter().any(|l| l == "UNREAD")
    }

    pub fn is_starred(&self) -> bool {
        self.label_ids.iter().any(|l| l == "STARRED")
    }

    pub fn is_draft(&self) -> bool {
        self.label_ids.iter().any(|l| l == "DRAFT")
    }

    /// Recursively extract `text/html`, `text/plain`, `text/calendar` (`.ics`), and attachments.
    pub fn extract_bodies(&self) -> ExtractedBodies {
        let mut out = ExtractedBodies::default();
        if let Some(payload) = &self.payload {
            collect_parts(payload, &mut out);
        }
        out
    }
}

fn collect_parts(part: &MessagePart, out: &mut ExtractedBodies) {
    let mime = part.mime_type.as_deref().unwrap_or("").to_ascii_lowercase();
    let filename = part
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let content_id = part
        .headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("Content-ID"))
        .map(|h| h.value.trim_matches(|c| c == '<' || c == '>').to_string());

    let decoded_bytes = part
        .body
        .as_ref()
        .and_then(|b| b.data.as_deref())
        .and_then(decode_gmail_base64);

    if mime == "text/html" && filename.is_none() {
        if let Some(bytes) = decoded_bytes {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            match &mut out.html {
                Some(existing) => existing.push_str(&text),
                None => out.html = Some(text),
            }
        }
    } else if mime == "text/plain" && filename.is_none() {
        if let Some(bytes) = decoded_bytes {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            match &mut out.plain {
                Some(existing) => {
                    existing.push('\n');
                    existing.push_str(&text);
                }
                None => out.plain = Some(text),
            }
        }
    } else if mime == "text/calendar"
        || mime == "application/ics"
        || filename.is_some_and(|f| f.to_ascii_lowercase().ends_with(".ics"))
    {
        if let Some(bytes) = &decoded_bytes {
            if out.calendar_ics.is_none() {
                out.calendar_ics = Some(String::from_utf8_lossy(bytes).into_owned());
            }
        }
        if let Some(fname) = filename {
            out.attachments.push(AttachmentMeta {
                filename: fname.to_string(),
                mime_type: mime.clone(),
                size: part.body.as_ref().map(|b| b.size).unwrap_or(0),
                attachment_id: part.body.as_ref().and_then(|b| b.attachment_id.clone()),
                content_id,
                inline_data: decoded_bytes,
            });
        }
    } else if filename.is_some()
        || part
            .body
            .as_ref()
            .and_then(|b| b.attachment_id.as_ref())
            .is_some()
    {
        let fname = filename.unwrap_or("attachment").to_string();
        out.attachments.push(AttachmentMeta {
            filename: fname,
            mime_type: mime,
            size: part.body.as_ref().map(|b| b.size).unwrap_or(0),
            attachment_id: part.body.as_ref().and_then(|b| b.attachment_id.clone()),
            content_id,
            inline_data: decoded_bytes,
        });
    }

    for child in &part.parts {
        collect_parts(child, out);
    }
}

/// Decode HTML entities, strip invisible/zero-width email preheader padding characters,
/// and collapse runs of whitespace in Gmail snippet strings.
pub fn clean_snippet(raw: &str) -> String {
    let decoded = decode_html_entities(raw);
    let mut out = String::with_capacity(decoded.len());
    let mut prev_space = true;

    for ch in decoded.chars() {
        if is_invisible_preheader_char(ch) {
            continue;
        }
        if ch.is_whitespace() || ch == '\u{00a0}' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn deserialize_clean_snippet<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?.unwrap_or_default();
    Ok(clean_snippet(&raw))
}

fn is_invisible_preheader_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{034f}'
            | '\u{00ad}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202f}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
    )
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = input[i + 1..].find(';') {
                if semi_rel > 0 && semi_rel <= 12 {
                    let entity = &input[i + 1..i + 1 + semi_rel];
                    if let Some(decoded) = decode_single_entity(entity) {
                        out.push_str(&decoded);
                        i += semi_rel + 2;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    let mapped = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "rsquo" => "’",
        "lsquo" => "‘",
        "rdquo" => "”",
        "ldquo" => "“",
        "zwnj" | "zwj" | "shy" => "",
        _ => return None,
    };
    Some(mapped.to_string())
}

/// Returns true when a Gmail HTTP `403 Forbidden` response body indicates a transient
/// rate-limit/quota error (which should be retried with backoff) rather than a genuine
/// permission/scope error.
pub fn is_retryable_403_rate_limit(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    if lower.contains("insufficientpermissions")
        || lower.contains("access_token_scope_insufficient")
        || lower.contains("insufficient authentication scopes")
    {
        return false;
    }
    lower.contains("ratelimitexceeded")
        || lower.contains("userratelimitexceeded")
        || lower.contains("rate_limit_exceeded")
        || lower.contains("quota exceeded")
        || lower.contains("totalquerycostperminuteperuser")
}

pub fn decode_gmail_base64(input: &str) -> Option<Vec<u8>> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    URL_SAFE_NO_PAD
        .decode(&cleaned)
        .or_else(|_| URL_SAFE.decode(&cleaned))
        .or_else(|_| STANDARD.decode(&cleaned))
        .ok()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryListResponse {
    #[serde(default)]
    pub history: Vec<HistoryRecord>,
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub history_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecord {
    pub id: String,
    #[serde(default)]
    pub messages: Vec<HistoryMessageRef>,
    #[serde(default)]
    pub messages_added: Vec<HistoryMessageChange>,
    #[serde(default)]
    pub messages_deleted: Vec<HistoryMessageChange>,
    #[serde(default)]
    pub labels_added: Vec<HistoryLabelChange>,
    #[serde(default)]
    pub labels_removed: Vec<HistoryLabelChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMessageRef {
    pub id: String,
    #[serde(default)]
    pub thread_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMessageChange {
    pub message: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryLabelChange {
    pub message: Message,
    #[serde(default)]
    pub label_ids: Vec<String>,
}

/// Result of calling `list_history`: distinguishes `404` expired historyId from other errors.
#[derive(Debug, Clone)]
pub enum HistorySyncResult {
    Updated(HistoryListResponse),
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub id: String,
    #[serde(default)]
    pub message: Option<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftListResponse {
    #[serde(default)]
    pub drafts: Vec<Draft>,
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub result_size_estimate: u32,
}

#[derive(Debug, Clone)]
pub struct AttachmentData {
    pub size: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct AttachmentResponse {
    #[serde(default)]
    size: u64,
    #[serde(default)]
    data: Option<String>,
}

/// Official Gmail REST API v1 client with concurrency limiting and exponential backoff.
#[derive(Debug, Clone)]
pub struct GmailClient {
    http: reqwest::Client,
    tokens: TokenManager,
    semaphore: Arc<Semaphore>,
    base_url: String,
}

impl GmailClient {
    pub fn new(tokens: TokenManager) -> Self {
        Self {
            http: reqwest::Client::new(),
            tokens,
            semaphore: Arc::new(Semaphore::new(DEFAULT_MAX_CONCURRENCY)),
            base_url: DEFAULT_GMAIL_BASE_URL.to_string(),
        }
    }

    pub fn with_concurrency(mut self, max_concurrent: usize) -> Self {
        self.semaphore = Arc::new(Semaphore::new(max_concurrent.max(1)));
        self
    }

    pub fn token_manager(&self) -> &TokenManager {
        &self.tokens
    }

    async fn send_request_text(
        &self,
        method: Method,
        url: Url,
        body: Option<serde_json::Value>,
    ) -> Result<(StatusCode, String)> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| anyhow!("Gmail client semaphore closed"))?;

        let mut refreshed_on_401 = false;
        let mut backoff_ms: u64 = 1000;

        for attempt in 0..=MAX_RETRIES {
            let token = self.tokens.access_token().await?;
            let mut req = self
                .http
                .request(method.clone(), url.clone())
                .bearer_auth(token);
            if let Some(ref json_body) = body {
                req = req.json(json_body);
            }

            let resp = match req.send().await {
                Ok(r) => r,
                Err(err) if attempt < MAX_RETRIES && (err.is_timeout() || err.is_connect()) => {
                    let jitter_ms = rand::thread_rng().gen_range(0..=250);
                    tokio::time::sleep(Duration::from_millis(backoff_ms + jitter_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(15_000);
                    continue;
                }
                Err(err) => {
                    return Err(err).with_context(|| format!("Gmail API request failed: {url}"));
                }
            };

            let status = resp.status();
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(Duration::from_secs);

            if status == StatusCode::UNAUTHORIZED && !refreshed_on_401 {
                refreshed_on_401 = true;
                self.tokens.force_refresh().await?;
                continue;
            }

            let text = resp.text().await.unwrap_or_default();

            let is_retryable_status = status == StatusCode::TOO_MANY_REQUESTS
                || status.is_server_error()
                || (status == StatusCode::FORBIDDEN && is_retryable_403_rate_limit(&text));

            if is_retryable_status && attempt < MAX_RETRIES {
                let jitter_ms = rand::thread_rng().gen_range(0..=250);
                let delay =
                    retry_after.unwrap_or_else(|| Duration::from_millis(backoff_ms + jitter_ms));
                tokio::time::sleep(delay).await;
                backoff_ms = (backoff_ms * 2).min(15_000);
                continue;
            }

            return Ok((status, text));
        }

        bail!("Gmail API request exhausted retries for {url}")
    }

    async fn send_json<T: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        url: Url,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let (status, text) = self.send_request_text(method, url.clone(), body).await?;
        if !status.is_success() {
            bail!("Gmail API error ({status}) for {url}: {text}");
        }
        serde_json::from_str::<T>(&text)
            .with_context(|| format!("failed to decode Gmail API response for {url}"))
    }

    pub async fn get_profile(&self) -> Result<Profile> {
        let url = Url::parse(&format!("{}/profile", self.base_url))?;
        self.send_json(Method::GET, url, None).await
    }

    pub async fn list_labels(&self) -> Result<Vec<Label>> {
        let url = Url::parse(&format!("{}/labels", self.base_url))?;
        let resp: LabelListResponse = self.send_json(Method::GET, url, None).await?;
        Ok(resp.labels)
    }

    pub async fn list_threads(
        &self,
        query: &str,
        max_results: u32,
        page_token: Option<&str>,
    ) -> Result<ThreadListResponse> {
        let q = if query.trim().is_empty() {
            None
        } else {
            Some(query)
        };
        self.list_threads_with_labels(q, &[], max_results, page_token)
            .await
    }

    /// List threads using strict `labelIds` filtering and/or optional Gmail search `query`.
    pub async fn list_threads_with_labels(
        &self,
        query: Option<&str>,
        label_ids: &[&str],
        max_results: u32,
        page_token: Option<&str>,
    ) -> Result<ThreadListResponse> {
        let mut url = Url::parse(&format!("{}/threads", self.base_url))?;
        {
            let mut qp = url.query_pairs_mut();
            if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
                qp.append_pair("q", q);
            }
            for label_id in label_ids {
                let id = label_id.trim();
                if !id.is_empty() {
                    qp.append_pair("labelIds", id);
                }
            }
            qp.append_pair("maxResults", &max_results.to_string());
            if let Some(pt) = page_token {
                qp.append_pair("pageToken", pt);
            }
        }
        self.send_json(Method::GET, url, None).await
    }

    pub async fn get_thread(&self, thread_id: &str, format: ThreadFormat) -> Result<Thread> {
        let mut url = Url::parse(&format!("{}/threads/{thread_id}", self.base_url))?;
        url.query_pairs_mut()
            .append_pair("format", format.as_api_str());
        self.send_json(Method::GET, url, None).await
    }

    /// Incremental sync via `history.list`. Returns `HistorySyncResult::Expired` on `404`.
    pub async fn list_history(
        &self,
        start_history_id: &str,
        page_token: Option<&str>,
    ) -> Result<HistorySyncResult> {
        let mut url = Url::parse(&format!("{}/history", self.base_url))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("startHistoryId", start_history_id);
            if let Some(pt) = page_token {
                qp.append_pair("pageToken", pt);
            }
        }

        let (status, text) = self
            .send_request_text(Method::GET, url.clone(), None)
            .await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(HistorySyncResult::Expired);
        }
        if !status.is_success() {
            bail!("Gmail history.list error ({status}): {text}");
        }
        let parsed: HistoryListResponse = serde_json::from_str(&text)
            .with_context(|| format!("failed to decode history response for {url}"))?;
        Ok(HistorySyncResult::Updated(parsed))
    }

    pub async fn modify_thread_labels(
        &self,
        thread_id: &str,
        add_label_ids: &[&str],
        remove_label_ids: &[&str],
    ) -> Result<Thread> {
        let url = Url::parse(&format!("{}/threads/{thread_id}/modify", self.base_url))?;
        let payload = json!({
            "addLabelIds": add_label_ids,
            "removeLabelIds": remove_label_ids,
        });
        self.send_json(Method::POST, url, Some(payload)).await
    }

    pub async fn archive_thread(&self, thread_id: &str) -> Result<Thread> {
        self.modify_thread_labels(thread_id, &[], &["INBOX"]).await
    }

    pub async fn unarchive_thread(&self, thread_id: &str) -> Result<Thread> {
        self.modify_thread_labels(thread_id, &["INBOX"], &[]).await
    }

    pub async fn star_thread(&self, thread_id: &str) -> Result<Thread> {
        self.modify_thread_labels(thread_id, &["STARRED"], &[])
            .await
    }

    pub async fn unstar_thread(&self, thread_id: &str) -> Result<Thread> {
        self.modify_thread_labels(thread_id, &[], &["STARRED"])
            .await
    }

    pub async fn mark_read(&self, thread_id: &str) -> Result<Thread> {
        self.modify_thread_labels(thread_id, &[], &["UNREAD"]).await
    }

    pub async fn mark_unread(&self, thread_id: &str) -> Result<Thread> {
        self.modify_thread_labels(thread_id, &["UNREAD"], &[]).await
    }

    pub async fn trash_thread(&self, thread_id: &str) -> Result<Thread> {
        let url = Url::parse(&format!("{}/threads/{thread_id}/trash", self.base_url))?;
        self.send_json(Method::POST, url, None).await
    }

    pub async fn untrash_thread(&self, thread_id: &str) -> Result<Thread> {
        let url = Url::parse(&format!("{}/threads/{thread_id}/untrash", self.base_url))?;
        self.send_json(Method::POST, url, None).await
    }

    pub async fn send_message(
        &self,
        raw_base64url: &str,
        thread_id: Option<&str>,
    ) -> Result<Message> {
        let url = Url::parse(&format!("{}/messages/send", self.base_url))?;
        let mut payload = json!({ "raw": raw_base64url });
        if let Some(tid) = thread_id {
            payload["threadId"] = json!(tid);
        }
        self.send_json(Method::POST, url, Some(payload)).await
    }

    pub async fn list_drafts(
        &self,
        max_results: u32,
        page_token: Option<&str>,
    ) -> Result<DraftListResponse> {
        let mut url = Url::parse(&format!("{}/drafts", self.base_url))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("maxResults", &max_results.to_string());
            if let Some(pt) = page_token {
                qp.append_pair("pageToken", pt);
            }
        }
        self.send_json(Method::GET, url, None).await
    }

    /// Resolve a Gmail `draft.id` from a draft `message.id` (as returned by `threads.get`).
    pub async fn find_draft_id_by_message_id(&self, message_id: &str) -> Result<Option<String>> {
        let mut page_token: Option<String> = None;
        for _ in 0..5 {
            let page = self.list_drafts(100, page_token.as_deref()).await?;
            for draft in page.drafts {
                if draft.message.as_ref().is_some_and(|m| m.id == message_id) {
                    return Ok(Some(draft.id));
                }
            }
            page_token = page.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(None)
    }

    pub async fn create_draft(
        &self,
        raw_base64url: &str,
        thread_id: Option<&str>,
    ) -> Result<Draft> {
        let url = Url::parse(&format!("{}/drafts", self.base_url))?;
        let mut message = json!({ "raw": raw_base64url });
        if let Some(tid) = thread_id {
            message["threadId"] = json!(tid);
        }
        let payload = json!({ "message": message });
        self.send_json(Method::POST, url, Some(payload)).await
    }

    pub async fn update_draft(
        &self,
        draft_id: &str,
        raw_base64url: &str,
        thread_id: Option<&str>,
    ) -> Result<Draft> {
        let url = Url::parse(&format!("{}/drafts/{draft_id}", self.base_url))?;
        let mut message = json!({ "raw": raw_base64url });
        if let Some(tid) = thread_id {
            message["threadId"] = json!(tid);
        }
        let payload = json!({ "message": message });
        self.send_json(Method::PUT, url, Some(payload)).await
    }

    pub async fn send_draft(&self, draft_id: &str) -> Result<Message> {
        let url = Url::parse(&format!("{}/drafts/send", self.base_url))?;
        let payload = json!({ "id": draft_id });
        self.send_json(Method::POST, url, Some(payload)).await
    }

    pub async fn delete_draft(&self, draft_id: &str) -> Result<()> {
        let url = Url::parse(&format!("{}/drafts/{draft_id}", self.base_url))?;
        let (status, text) = self
            .send_request_text(Method::DELETE, url.clone(), None)
            .await?;
        if !status.is_success() {
            bail!("Gmail delete_draft error ({status}) for {url}: {text}");
        }
        Ok(())
    }

    pub async fn get_attachment(
        &self,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<AttachmentData> {
        let url = Url::parse(&format!(
            "{}/messages/{message_id}/attachments/{attachment_id}",
            self.base_url
        ))?;
        let resp: AttachmentResponse = self.send_json(Method::GET, url, None).await?;
        let data = resp
            .data
            .as_deref()
            .and_then(decode_gmail_base64)
            .unwrap_or_default();
        Ok(AttachmentData {
            size: resp.size,
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_403_rate_limit_vs_permission_errors() {
        let rate_limit_body = r#"{
            "error": {
                "code": 403,
                "message": "Quota exceeded for quota metric 'Queries' and limit 'totalQueryCostPerMinutePerUser'",
                "errors": [{"reason": "rateLimitExceeded"}]
            }
        }"#;
        assert!(is_retryable_403_rate_limit(rate_limit_body));

        let user_rate_limit = r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#;
        assert!(is_retryable_403_rate_limit(user_rate_limit));

        let perm_err = r#"{
            "error": {
                "code": 403,
                "message": "Request had insufficient authentication scopes.",
                "errors": [{"reason": "insufficientPermissions"}]
            }
        }"#;
        assert!(!is_retryable_403_rate_limit(perm_err));

        let scope_err = r#"{"error":{"status":"PERMISSION_DENIED","details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#;
        assert!(!is_retryable_403_rate_limit(scope_err));
    }

    #[test]
    fn clean_snippet_decodes_entities_and_strips_preheader_padding() {
        let raw = "Don&#39;t miss Q&amp;A &quot;live&quot; &#x27;today&#x27;!\u{034f}\u{200c}\u{200b}&#847;&zwnj;&nbsp;&nbsp;&nbsp;\u{feff}   …";
        assert_eq!(clean_snippet(raw), "Don't miss Q&A \"live\" 'today'! …");

        let msg: Message = serde_json::from_value(json!({
            "id": "m1",
            "threadId": "t1",
            "snippet": "Alice&#39;s update &mdash; ready\u{034f}\u{200c}   now"
        }))
        .expect("deserialize message");
        assert_eq!(msg.snippet, "Alice's update — ready now");
    }
}
