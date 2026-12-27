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
}

#[derive(Debug, Deserialize)]
struct GoogleErrorItem {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    message: String,
}

/// Format a Google Workspace REST API HTTP error response into a clear, actionable error.
pub fn format_google_api_error(service: &str, status: StatusCode, body: &str) -> anyhow::Error {
    if let Ok(env) = serde_json::from_str::<GoogleErrorEnvelope>(body) {
        if let Some(err) = env.error {
            let reason = err
                .errors
                .first()
                .map(|e| e.reason.as_str())
                .unwrap_or(err.status.as_str());
            let detail = if !err.message.is_empty() {
                err.message.as_str()
            } else {
                err.errors
                    .first()
                    .map(|e| e.message.as_str())
                    .unwrap_or("unknown error")
            };
            let code = err.code.unwrap_or(status.as_u16());
            if reason == "insufficientPermissions" || reason == "ACCESS_TOKEN_SCOPE_INSUFFICIENT" {
                return anyhow!(
                    "{service} API {code} ({reason}): {detail} — run `gdocs-dash auth login` to grant Drive, Docs, and Sheets scopes"
                );
            }
            if !reason.is_empty() {
                return anyhow!("{service} API {code} ({reason}): {detail}");
            }
            return anyhow!("{service} API {code}: {detail}");
        }
    }
    let snippet: String = body.trim().chars().take(240).collect();
    anyhow!("{service} API HTTP {}: {}", status.as_u16(), snippet)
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
}
