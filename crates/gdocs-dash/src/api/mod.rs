//! Official public Google Workspace REST API clients (Drive v3, Docs v1, Sheets v4).

pub mod docs;
pub mod drive;
pub mod sheets;

use anyhow::anyhow;
use reqwest::StatusCode;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct GoogleErrorEnvelope {
    error: Option<GoogleErrorBody>,
}

#[derive(Debug, Deserialize)]
struct GoogleErrorBody {
    #[serde(default)]
    code: Option<u16>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    errors: Vec<GoogleErrorItem>,
    #[serde(default)]
    details: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct GoogleErrorItem {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    message: String,
}

/// Format a Google Workspace REST API HTTP error response into a clear, actionable error,
/// preserving any Google Cloud Console `activationUrl` from structured error details.
pub fn format_google_api_error(service: &str, status: StatusCode, body: &str) -> anyhow::Error {
    if let Ok(env) = serde_json::from_str::<GoogleErrorEnvelope>(body) {
        if let Some(err) = env.error {
            let mut reason = err
                .errors
                .first()
                .map(|e| e.reason.as_str())
                .unwrap_or(err.status.as_str())
                .to_string();
            let mut activation_url: Option<String> = None;

            for detail in &err.details {
                if reason.is_empty() || reason == "PERMISSION_DENIED" {
                    if let Some(r) = detail.get("reason").and_then(|v| v.as_str()) {
                        reason = r.to_string();
                    }
                }
                if activation_url.is_none() {
                    if let Some(url) = detail
                        .get("metadata")
                        .and_then(|m| m.get("activationUrl"))
                        .and_then(|v| v.as_str())
                    {
                        activation_url = Some(url.to_string());
                    }
                }
            }

            let detail = if !err.message.is_empty() {
                err.message.as_str()
            } else {
                err.errors
                    .first()
                    .map(|e| e.message.as_str())
                    .unwrap_or("unknown error")
            };
            let code = err.code.unwrap_or(status.as_u16());
            let mut msg = if !reason.is_empty() {
                format!("{service} API {code} ({reason}): {detail}")
            } else {
                format!("{service} API {code}: {detail}")
            };

            if reason == "insufficientPermissions" || reason == "ACCESS_TOKEN_SCOPE_INSUFFICIENT" {
                msg.push_str(
                    " — press L or run `gdocs-dash auth login` to grant Drive, Docs, and Sheets scopes",
                );
            } else if let Some(url) = activation_url {
                if !msg.contains(&url) {
                    msg.push_str(&format!(" — Enable API at {url}"));
                }
            }
            return anyhow!(msg);
        }
    }
    let snippet: String = body.trim().chars().take(240).collect();
    anyhow!("{service} API HTTP {}: {}", status.as_u16(), snippet)
}

/// Extract the first `https://...` URL from an API error message (e.g. Google Cloud Console activation URL).
pub fn extract_first_https_url(text: &str) -> Option<String> {
    for word in text.split_whitespace() {
        if word.starts_with("https://") {
            let cleaned = word.trim_end_matches(['.', ',', ';', ')', ']', '>', '"', '\'']);
            if cleaned.len() > "https://".len() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_google_api_json_error() {
        let raw = r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED","errors":[{"reason":"insufficientPermissions","message":"Insufficient Permission"}]}}"#;
        let err = format_google_api_error("Drive", StatusCode::FORBIDDEN, raw);
        let msg = err.to_string();
        assert!(msg.contains("403"));
        assert!(msg.contains("gdocs-dash auth login"));
    }

    #[test]
    fn extracts_service_disabled_activation_url_from_details() {
        let raw = r#"{"error":{"code":403,"message":"Google Docs API has not been used in project 123 before or it is disabled.","status":"PERMISSION_DENIED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"SERVICE_DISABLED","metadata":{"activationUrl":"https://console.developers.google.com/apis/api/docs.googleapis.com/overview?project=123"}}]}}"#;
        let err = format_google_api_error("Docs", StatusCode::FORBIDDEN, raw);
        let msg = err.to_string();
        assert!(msg.contains("SERVICE_DISABLED"));
        assert_eq!(
            extract_first_https_url(&msg).as_deref(),
            Some("https://console.developers.google.com/apis/api/docs.googleapis.com/overview?project=123")
        );
    }
}
