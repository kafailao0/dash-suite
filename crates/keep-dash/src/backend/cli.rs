use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::backend::{
    AuthStatus, ChecklistSyncStep, CreateNoteRequest, NoteBackend, NoteLockPool, UpdateNoteRequest,
};
use crate::config::CliBackendConfig;
use crate::model::{Note, NoteColor};

/// Wire protocol version for JSON-over-stdio CLI adapters.
pub const CLI_PROTOCOL_VERSION: u32 = 1;

/// Single JSON request written to the external CLI adapter's stdin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliRequest {
    pub version: u32,
    pub op: String,
    #[serde(default)]
    pub params: Value,
}

/// Single-process batch JSON request for checklist reconciliation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliBatchRequest {
    pub version: u32,
    pub op: String,
    pub note_id: String,
    pub steps: Vec<ChecklistSyncStep>,
}

/// JSON response envelope read from the external CLI adapter's stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub struct CliResponse<T> {
    pub ok: bool,
    #[serde(default = "default_none")]
    pub data: Option<T>,
    #[serde(default)]
    pub error: Option<String>,
}

fn default_none<T>() -> Option<T> {
    None
}

/// External JSON-over-stdio note backend speaking protocol v1.
#[derive(Debug)]
pub struct CliBackend {
    config: CliBackendConfig,
    locks: NoteLockPool,
}

impl CliBackend {
    /// Construct a `CliBackend` from `config`.
    ///
    /// Succeeds even if `config.command` is empty so the TUI can check
    /// [`CliBackend::is_unconfigured`] and show the sign-in / setup flow.
    pub fn new(config: CliBackendConfig) -> Self {
        Self {
            config,
            locks: NoteLockPool::new(),
        }
    }

    pub fn config(&self) -> &CliBackendConfig {
        &self.config
    }

    /// Returns `true` when `cli.command` has not been configured.
    pub fn is_unconfigured(&self) -> bool {
        self.config.is_unconfigured()
    }

    async fn exec_raw(&self, extra_args: &[String], stdin_payload: &str) -> Result<String> {
        let Some((program, base_args)) = self.config.command.split_first() else {
            bail!("CLI backend is not configured: set `cli.command` in config.toml");
        };

        let mut cmd = Command::new(program);
        cmd.args(base_args)
            .args(extra_args)
            .envs(&self.config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn CLI backend `{program}`"))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_payload.as_bytes())
                .await
                .with_context(|| format!("failed to write request to `{program}` stdin"))?;
            stdin.shutdown().await.ok();
        }

        let output = child
            .wait_with_output()
            .await
            .with_context(|| format!("failed to wait on CLI backend `{program}`"))?;

        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            bail!(
                "CLI backend `{program}` exited with {}: {}",
                output.status,
                detail
            );
        }

        Ok(stdout)
    }

    async fn call<T: DeserializeOwned>(&self, op: &str, params: Value) -> Result<T> {
        let req = build_request(op, params);
        let mut payload =
            serde_json::to_string(&req).context("failed to serialize CLI backend request")?;
        payload.push('\n');
        let stdout = self.exec_raw(&[], &payload).await?;
        parse_cli_response(&stdout)
    }

    async fn call_unit(&self, op: &str, params: Value) -> Result<()> {
        let req = build_request(op, params);
        let mut payload =
            serde_json::to_string(&req).context("failed to serialize CLI backend request")?;
        payload.push('\n');
        let stdout = self.exec_raw(&[], &payload).await?;
        parse_cli_unit_response(&stdout)
    }
}

/// Build a versioned CLI request envelope.
pub fn build_request(op: &str, params: Value) -> CliRequest {
    CliRequest {
        version: CLI_PROTOCOL_VERSION,
        op: op.to_string(),
        params,
    }
}

/// Build a versioned single-request batch payload (`"op": "batch"`).
pub fn build_batch_request(note_id: &str, steps: &[ChecklistSyncStep]) -> CliBatchRequest {
    CliBatchRequest {
        version: CLI_PROTOCOL_VERSION,
        op: "batch".to_string(),
        note_id: note_id.to_string(),
        steps: steps.to_vec(),
    }
}

/// Expand checklist sync steps into individual v1 [`CliRequest`] items for JSONL batch mode.
pub fn build_jsonl_step_requests(note_id: &str, steps: &[ChecklistSyncStep]) -> Vec<CliRequest> {
    let mut requests = Vec::new();
    for step in steps {
        match step {
            ChecklistSyncStep::UpdateTitle(title) => {
                requests.push(build_request(
                    "update",
                    json!({
                        "note_id": note_id,
                        "title": title,
                    }),
                ));
            }
            ChecklistSyncStep::RemoveItems(ids) => {
                for item_id in ids {
                    requests.push(build_request(
                        "remove-item",
                        json!({
                            "note_id": note_id,
                            "item_id": item_id,
                        }),
                    ));
                }
            }
            ChecklistSyncStep::AddItem {
                text,
                checked,
                index,
            } => {
                requests.push(build_request(
                    "add-item",
                    json!({
                        "note_id": note_id,
                        "text": text,
                        "checked": checked,
                        "index": index,
                    }),
                ));
            }
            ChecklistSyncStep::SetItemsChecked(updates) => {
                if !updates.is_empty() {
                    requests.push(build_request(
                        "set-items-checked",
                        json!({
                            "note_id": note_id,
                            "updates": updates,
                        }),
                    ));
                }
            }
            ChecklistSyncStep::UpdateItem { item_id, text } => {
                requests.push(build_request(
                    "update-item",
                    json!({
                        "note_id": note_id,
                        "item_id": item_id,
                        "text": text,
                    }),
                ));
            }
            ChecklistSyncStep::ReorderItems(item_ids) => {
                requests.push(build_request(
                    "reorder-items",
                    json!({
                        "note_id": note_id,
                        "item_ids": item_ids,
                    }),
                ));
            }
        }
    }
    requests
}

/// Serialize checklist reconciliation steps for either single-JSON `"batch"` mode
/// (`use_jsonl == false`) or newline-delimited JSONL mode (`use_jsonl == true`).
pub fn serialize_batch_payload(
    note_id: &str,
    steps: &[ChecklistSyncStep],
    use_jsonl: bool,
) -> Result<String> {
    if use_jsonl {
        let requests = build_jsonl_step_requests(note_id, steps);
        let mut out = String::new();
        for req in requests {
            out.push_str(
                &serde_json::to_string(&req).context("failed to serialize JSONL batch request")?,
            );
            out.push('\n');
        }
        Ok(out)
    } else {
        let batch = build_batch_request(note_id, steps);
        let mut out = serde_json::to_string(&batch).context("failed to serialize batch request")?;
        out.push('\n');
        Ok(out)
    }
}

/// Parse a single JSON `CliResponse<T>` from stdout.
pub fn parse_cli_response<T: DeserializeOwned>(stdout: &str) -> Result<T> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        bail!("CLI backend produced empty stdout");
    }
    let env: CliResponse<T> = serde_json::from_str(trimmed)
        .with_context(|| format!("failed to parse CLI backend JSON response: {trimmed}"))?;
    if !env.ok {
        let msg = env
            .error
            .unwrap_or_else(|| "CLI backend returned ok=false".to_string());
        return Err(anyhow!(msg));
    }
    env.data
        .ok_or_else(|| anyhow!("CLI backend returned ok=true with missing data"))
}

/// Parse a unit JSON `CliResponse<Value>` (e.g. for `delete`) from stdout.
pub fn parse_cli_unit_response(stdout: &str) -> Result<()> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        bail!("CLI backend produced empty stdout");
    }
    let env: CliResponse<Value> = serde_json::from_str(trimmed)
        .with_context(|| format!("failed to parse CLI backend JSON response: {trimmed}"))?;
    if !env.ok {
        let msg = env
            .error
            .unwrap_or_else(|| "CLI backend returned ok=false".to_string());
        return Err(anyhow!(msg));
    }
    Ok(())
}

/// Parse either a single JSON `CliResponse<Note>` or multi-line JSONL `CliResponse<Note>`
/// output from a batch invocation, verifying every line returned `ok: true`.
pub fn parse_batch_response(stdout: &str) -> Result<Note> {
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        bail!("CLI backend batch produced empty stdout");
    }
    if lines.len() == 1 {
        return parse_cli_response(lines[0]);
    }
    let mut last_note: Option<Note> = None;
    for line in lines {
        let note: Note = parse_cli_response(line)?;
        last_note = Some(note);
    }
    last_note.ok_or_else(|| anyhow!("CLI backend batch returned no note"))
}

#[async_trait]
impl NoteBackend for CliBackend {
    async fn auth_status(&self) -> Result<AuthStatus> {
        self.call("auth-status", json!({})).await
    }

    async fn login(&self, email: &str, token: &str) -> Result<AuthStatus> {
        self.call(
            "login",
            json!({
                "email": email,
                "token": token,
            }),
        )
        .await
    }

    async fn list(&self) -> Result<Vec<Note>> {
        self.call("list", json!({})).await
    }

    async fn get(&self, note_id: &str) -> Result<Note> {
        self.call("get", json!({ "note_id": note_id })).await
    }

    async fn search(&self, query: &str) -> Result<Vec<Note>> {
        self.call("search", json!({ "query": query })).await
    }

    async fn create(&self, req: CreateNoteRequest) -> Result<Note> {
        let params = serde_json::to_value(req).context("failed to serialize create request")?;
        self.call("create", params).await
    }

    async fn update(&self, note_id: &str, req: UpdateNoteRequest) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        let mut params = json!({ "note_id": note_id });
        if let Some(obj) = params.as_object_mut() {
            if let Some(title) = req.title {
                obj.insert("title".to_string(), Value::String(title));
            }
            if let Some(body) = req.body {
                obj.insert("body".to_string(), Value::String(body));
            }
            if let Some(labels) = req.labels {
                obj.insert("labels".to_string(), json!(labels));
            }
        }
        self.call("update", params).await
    }

    async fn add_item(
        &self,
        note_id: &str,
        text: &str,
        checked: bool,
        index: Option<usize>,
    ) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call(
            "add-item",
            json!({
                "note_id": note_id,
                "text": text,
                "checked": checked,
                "index": index,
            }),
        )
        .await
    }

    async fn update_item(&self, note_id: &str, item_id: &str, text: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call(
            "update-item",
            json!({
                "note_id": note_id,
                "item_id": item_id,
                "text": text,
            }),
        )
        .await
    }

    async fn remove_item(&self, note_id: &str, item_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call(
            "remove-item",
            json!({
                "note_id": note_id,
                "item_id": item_id,
            }),
        )
        .await
    }

    async fn set_items_checked(&self, note_id: &str, updates: &[(String, bool)]) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call(
            "set-items-checked",
            json!({
                "note_id": note_id,
                "updates": updates,
            }),
        )
        .await
    }

    async fn reorder_items(&self, note_id: &str, item_ids: &[String]) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call(
            "reorder-items",
            json!({
                "note_id": note_id,
                "item_ids": item_ids,
            }),
        )
        .await
    }

    async fn pin(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call("pin", json!({ "note_id": note_id })).await
    }

    async fn unpin(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call("unpin", json!({ "note_id": note_id })).await
    }

    async fn set_color(&self, note_id: &str, color: NoteColor) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call(
            "set-color",
            json!({
                "note_id": note_id,
                "color": color.as_str(),
            }),
        )
        .await
    }

    async fn archive(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call("archive", json!({ "note_id": note_id })).await
    }

    async fn unarchive(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call("unarchive", json!({ "note_id": note_id })).await
    }

    async fn trash(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call("trash", json!({ "note_id": note_id })).await
    }

    async fn untrash(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.call("untrash", json!({ "note_id": note_id })).await
    }

    async fn delete(&self, note_id: &str) -> Result<()> {
        let _guard = self.locks.acquire(note_id).await;
        self.call_unit("delete", json!({ "note_id": note_id }))
            .await
    }

    async fn apply_checklist_steps(
        &self,
        note_id: &str,
        steps: &[ChecklistSyncStep],
    ) -> Result<Note> {
        if steps.is_empty() {
            return self.get(note_id).await;
        }
        let _guard = self.locks.acquire(note_id).await;
        let use_jsonl = !self.config.batch_args.is_empty();
        let payload = serialize_batch_payload(note_id, steps, use_jsonl)?;
        let stdout = self.exec_raw(&self.config.batch_args, &payload).await?;
        parse_batch_response(&stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChecklistItem, NoteKind};
    use chrono::DateTime;

    fn sample_note() -> Note {
        let ts = DateTime::from_timestamp(1_735_000_000, 0).unwrap();
        Note {
            id: "note-42".to_string(),
            title: "Checklist".to_string(),
            kind: NoteKind::Checklist,
            body: String::new(),
            items: vec![ChecklistItem {
                id: "item-1".to_string(),
                text: "Done".to_string(),
                checked: true,
            }],
            pinned: true,
            archived: false,
            trashed: false,
            color: NoteColor::Sky,
            labels: vec!["ops".to_string()],
            attachments: Vec::new(),
            created_at: ts,
            updated_at: ts,
        }
    }

    #[test]
    fn cli_backend_unconfigured_detection() {
        let empty = CliBackend::new(CliBackendConfig::default());
        assert!(empty.is_unconfigured());

        let configured = CliBackend::new(CliBackendConfig {
            command: vec!["python3".to_string(), "adapter.py".to_string()],
            ..CliBackendConfig::default()
        });
        assert!(!configured.is_unconfigured());
    }

    #[test]
    fn auth_status_and_login_protocol_envelopes() {
        let status_req = build_request("auth-status", json!({}));
        let status_val: Value =
            serde_json::from_str(&serde_json::to_string(&status_req).unwrap()).unwrap();
        assert_eq!(status_val["version"], 1);
        assert_eq!(status_val["op"], "auth-status");
        assert_eq!(status_val["params"], json!({}));

        let authed: AuthStatus = parse_cli_response(
            r#"{"ok":true,"data":{"authenticated":true,"email":"user@example.com"}}"#,
        )
        .unwrap();
        assert_eq!(
            authed,
            AuthStatus {
                authenticated: true,
                email: Some("user@example.com".to_string()),
            }
        );

        let unauthed: AuthStatus =
            parse_cli_response(r#"{"ok":true,"data":{"authenticated":false,"email":null}}"#)
                .unwrap();
        assert_eq!(
            unauthed,
            AuthStatus {
                authenticated: false,
                email: None,
            }
        );

        let login_req = build_request(
            "login",
            json!({ "email": "user@example.com", "token": "oauth2_4/sample" }),
        );
        let login_val: Value =
            serde_json::from_str(&serde_json::to_string(&login_req).unwrap()).unwrap();
        assert_eq!(login_val["version"], 1);
        assert_eq!(login_val["op"], "login");
        assert_eq!(login_val["params"]["email"], "user@example.com");
        assert_eq!(login_val["params"]["token"], "oauth2_4/sample");
    }

    #[test]
    fn cli_request_and_response_envelope_parsing() {
        let req = build_request("set-color", json!({ "note_id": "n1", "color": "coral" }));
        let serialized = serde_json::to_string(&req).unwrap();
        let reparsed: Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed["version"], 1);
        assert_eq!(reparsed["op"], "set-color");
        assert_eq!(reparsed["params"]["note_id"], "n1");
        assert_eq!(reparsed["params"]["color"], "coral");

        let note = sample_note();
        let ok_json = serde_json::to_string(&json!({ "ok": true, "data": note })).unwrap();
        let parsed: Note = parse_cli_response(&ok_json).unwrap();
        assert_eq!(parsed, note);

        let err_json = r#"{"ok":false,"error":"permission denied"}"#;
        let err = parse_cli_response::<Note>(err_json).unwrap_err();
        assert!(err.to_string().contains("permission denied"));

        assert!(parse_cli_unit_response(r#"{"ok":true,"data":null}"#).is_ok());
        assert!(parse_cli_unit_response(r#"{"ok":false,"error":"not found"}"#).is_err());
    }

    #[test]
    fn batch_and_jsonl_payload_serialization_and_response_parsing() {
        let steps = vec![
            ChecklistSyncStep::UpdateTitle("Updated".to_string()),
            ChecklistSyncStep::RemoveItems(vec!["i1".to_string(), "i2".to_string()]),
            ChecklistSyncStep::UpdateItem {
                item_id: "i3".to_string(),
                text: "Renamed".to_string(),
            },
            ChecklistSyncStep::SetItemsChecked(vec![("i3".to_string(), true)]),
            ChecklistSyncStep::ReorderItems(vec!["i3".to_string()]),
            ChecklistSyncStep::AddItem {
                text: "New".to_string(),
                checked: false,
                index: Some(1),
            },
        ];

        // Single JSON batch payload
        let batch_payload = serialize_batch_payload("note-42", &steps, false).unwrap();
        let batch_val: CliBatchRequest = serde_json::from_str(batch_payload.trim()).unwrap();
        assert_eq!(batch_val.version, 1);
        assert_eq!(batch_val.op, "batch");
        assert_eq!(batch_val.note_id, "note-42");
        assert_eq!(batch_val.steps, steps);

        // JSONL batch payload (2 removes + 5 other ops = 7 lines)
        let jsonl_payload = serialize_batch_payload("note-42", &steps, true).unwrap();
        let lines: Vec<CliRequest> = jsonl_payload
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0].op, "update");
        assert_eq!(lines[1].op, "remove-item");
        assert_eq!(lines[2].op, "remove-item");
        assert_eq!(lines[3].op, "update-item");
        assert_eq!(lines[4].op, "set-items-checked");
        assert_eq!(lines[5].op, "reorder-items");
        assert_eq!(lines[6].op, "add-item");
        assert!(lines.iter().all(|r| r.version == 1));

        // Multi-line JSONL response returns last Note and fails if any line has ok=false
        let note1 = sample_note();
        let mut note2 = sample_note();
        note2.title = "Final".to_string();
        let jsonl_resp = format!(
            "{}\n{}\n",
            serde_json::to_string(&json!({ "ok": true, "data": note1 })).unwrap(),
            serde_json::to_string(&json!({ "ok": true, "data": note2 })).unwrap(),
        );
        assert_eq!(parse_batch_response(&jsonl_resp).unwrap().title, "Final");

        let failed_resp = format!(
            "{}\n{}\n",
            serde_json::to_string(&json!({ "ok": true, "data": note1 })).unwrap(),
            r#"{"ok":false,"error":"step 2 failed"}"#,
        );
        assert!(parse_batch_response(&failed_resp)
            .unwrap_err()
            .to_string()
            .contains("step 2 failed"));
    }
}
