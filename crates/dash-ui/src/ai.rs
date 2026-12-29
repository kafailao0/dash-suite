//! Shared AI engine, `q` AI-leader chord bar, multiline `✦ Draft intent` modal,
//! and interactive `agy` + `kmux` launcher modal (`AgyModalState`).

use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::modals::centered_fixed_rect;
use crate::terminal::is_submit_key;
use crate::theme;
use crate::vi_input::{ViAction, ViInput, ViMode};

/// Default fast model for one-shot AI actions (matching `cal-dash`).
pub const DEFAULT_FAST_MODEL: &str = "gemini-4-carbon-low";

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

// ---------------------------------------------------------------------------
// 1a. `agy` CLI Runner, JSON / Stream-JSON Parsers & Model Discovery
// ---------------------------------------------------------------------------

/// Configuration for invoking the local `agy` CLI in print mode (`-p`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyRunConfig {
    pub binary: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub timeout_secs: u64,
    pub conversation_id: Option<String>,
    pub disable_slash_commands: bool,
}

impl Default for AgyRunConfig {
    fn default() -> Self {
        Self {
            binary: "agy".to_string(),
            model: Some(DEFAULT_FAST_MODEL.to_string()),
            effort: None,
            timeout_secs: 45,
            conversation_id: None,
            disable_slash_commands: true,
        }
    }
}

/// Parsed response envelope from `agy --output-format json -p "<prompt>"`.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyJsonResponse {
    pub conversation_id: Option<String>,
    pub response: String,
    pub structured_output: Option<Value>,
}

/// Strip surrounding Markdown code fences (e.g. ```` ```json ... ``` ````) if present.
pub fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = match rest.find('\n') {
            Some(idx) => &rest[idx + 1..],
            None => rest,
        };
        if let Some(stripped) = after_lang.trim_end().strip_suffix("```") {
            return stripped.trim();
        }
    }
    trimmed
}

/// Extract the first brace-balanced JSON object `{ ... }` from `s`, respecting strings & escapes.
pub fn extract_json_object_slice(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escape = false;
    for (rel_idx, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&s[start..=start + rel_idx]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse the JSON envelope returned by `agy --output-format json -p ...`.
pub fn parse_agy_json_envelope(stdout: &str) -> Result<AgyJsonResponse> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        bail!("agy returned empty output");
    }

    let parsed: Value = serde_json::from_str(trimmed)
        .or_else(|_| {
            // Try last non-empty JSON line first, then brace-balanced slice
            for line in trimmed.lines().rev() {
                let l = line.trim();
                if l.starts_with('{') && l.ends_with('}') {
                    if let Ok(v) = serde_json::from_str::<Value>(l) {
                        return Ok(v);
                    }
                }
            }
            let slice = extract_json_object_slice(trimmed)
                .ok_or_else(|| anyhow!("no JSON object found in agy output"))?;
            serde_json::from_str::<Value>(slice).context("failed to parse agy JSON envelope")
        })
        .context("failed to parse agy JSON output")?;

    if let Some(status) = parsed.get("status").and_then(Value::as_str) {
        let upper = status.to_ascii_uppercase();
        if upper != "SUCCESS" && upper != "OK" {
            let err_msg = parsed
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| parsed.get("message").and_then(Value::as_str))
                .or_else(|| parsed.get("response").and_then(Value::as_str))
                .unwrap_or("unknown error");
            bail!("agy returned status {status}: {err_msg}");
        }
    }

    let conversation_id = parsed
        .get("conversation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let response = parsed
        .get("response")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let structured_output = parsed
        .get("structured_output")
        .filter(|v| !v.is_null())
        .cloned();

    Ok(AgyJsonResponse {
        conversation_id,
        response,
        structured_output,
    })
}

/// Build CLI args for `agy` print mode, ALWAYS placing `-p=<prompt>` at the very end.
///
/// Uses the `-p=<prompt>` form so prompts beginning with `-` (e.g. Markdown bullet lists)
/// are never misinterpreted as flags by `agy`'s CLI parser.
pub fn build_agy_print_args(
    cfg: &AgyRunConfig,
    output_format: &str,
    json_schema: Option<&str>,
    prompt: &str,
) -> Vec<String> {
    let mut args = vec!["--output-format".to_string(), output_format.to_string()];
    if let Some(schema) = json_schema {
        if !schema.trim().is_empty() {
            args.push("--json-schema".to_string());
            args.push(schema.to_string());
        }
    }
    if let Some(model) = cfg
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    if let Some(effort) = cfg
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--effort".to_string());
        args.push(effort.to_string());
    }
    if let Some(cid) = cfg
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--conversation".to_string());
        args.push(cid.to_string());
    }
    if cfg.disable_slash_commands {
        args.push("--disable-slash-commands".to_string());
    }
    if cfg.timeout_secs > 0 {
        args.push("--print-timeout".to_string());
        args.push(format!("{}s", cfg.timeout_secs));
    }
    args.push(format!("-p={prompt}"));
    args
}

async fn run_agy_json_raw(
    cfg: &AgyRunConfig,
    prompt: &str,
    json_schema: Option<&str>,
) -> Result<AgyJsonResponse> {
    let args = build_agy_print_args(cfg, "json", json_schema, prompt);
    let mut cmd = TokioCommand::new(&cfg.binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let wait_secs = cfg.timeout_secs.max(10).saturating_add(15);
    let output = tokio::time::timeout(Duration::from_secs(wait_secs), cmd.output())
        .await
        .map_err(|_| anyhow!("agy timed out after {}s", cfg.timeout_secs))?
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                anyhow!("`{}` CLI not found on PATH", cfg.binary)
            } else {
                anyhow!("failed to run `{}`: {err}", cfg.binary)
            }
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    if !output.status.success() {
        // Sometimes agy still writes a JSON error envelope to stdout; check it first
        if let Ok(env) = parse_agy_json_envelope(&stdout) {
            if !env.response.trim().is_empty() || env.structured_output.is_some() {
                return Ok(env);
            }
        }
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            format!("exit status {}", output.status)
        };
        bail!("agy failed: {detail}");
    }

    parse_agy_json_envelope(&stdout)
}

/// Run a one-shot text prompt via `agy --output-format json ... -p <prompt>`.
pub async fn invoke_agy_text(cfg: &AgyRunConfig, prompt: &str) -> Result<AgyJsonResponse> {
    run_agy_json_raw(cfg, prompt, None).await
}

/// Run a one-shot structured JSON prompt via `agy --output-format json --json-schema ... -p <prompt>`.
///
/// Prefers `structured_output`, falling back to parsing `response` with code-fence stripping
/// and brace-balanced JSON object extraction.
pub async fn invoke_agy_structured<T: DeserializeOwned>(
    cfg: &AgyRunConfig,
    prompt: &str,
    json_schema: &str,
) -> Result<(T, AgyJsonResponse)> {
    let env = run_agy_json_raw(cfg, prompt, Some(json_schema)).await?;
    if let Some(ref val) = env.structured_output {
        if let Ok(parsed) = serde_json::from_value::<T>(val.clone()) {
            return Ok((parsed, env));
        }
    }
    let cleaned = strip_code_fences(&env.response);
    if let Ok(parsed) = serde_json::from_str::<T>(cleaned) {
        return Ok((parsed, env));
    }
    if let Some(slice) = extract_json_object_slice(cleaned) {
        if let Ok(parsed) = serde_json::from_str::<T>(slice) {
            return Ok((parsed, env));
        }
    }
    bail!(
        "failed to decode structured JSON from agy response: {}",
        truncate_preview(&env.response, 160)
    );
}

/// Events emitted by `agy --output-format stream-json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyStreamEvent {
    Init {
        conversation_id: String,
        model: Option<String>,
    },
    TextDelta(String),
    Done {
        conversation_id: Option<String>,
        response: String,
    },
    Error(String),
}

/// Parse one NDJSON line emitted by `agy --output-format stream-json`.
pub fn parse_agy_stream_line(line: &str) -> Option<AgyStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let ev = v.get("event").and_then(Value::as_str)?;
    match ev {
        "init" => {
            let cid = v
                .get("conversation_id")
                .and_then(Value::as_str)
                .or_else(|| {
                    v.get("init")
                        .and_then(|i| i.get("conversation_id"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("")
                .to_string();
            let model = v
                .get("init")
                .and_then(|i| i.get("model"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            Some(AgyStreamEvent::Init {
                conversation_id: cid,
                model,
            })
        }
        "step_update" => {
            let su = v.get("step_update")?;
            let step_type = su.get("step_type").and_then(Value::as_str).unwrap_or("");
            if step_type == "agent_response" {
                let delta = su.get("text_delta").and_then(Value::as_str)?;
                if !delta.is_empty() {
                    return Some(AgyStreamEvent::TextDelta(delta.to_string()));
                }
            }
            None
        }
        "result" => {
            let res = v.get("result")?;
            let status = res
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("SUCCESS");
            if !status.eq_ignore_ascii_case("SUCCESS") && !status.eq_ignore_ascii_case("OK") {
                let msg = res
                    .get("error")
                    .and_then(Value::as_str)
                    .or_else(|| res.get("response").and_then(Value::as_str))
                    .unwrap_or("agy stream failed");
                return Some(AgyStreamEvent::Error(format!("{status}: {msg}")));
            }
            let cid = res
                .get("conversation_id")
                .and_then(Value::as_str)
                .or_else(|| v.get("conversation_id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let response = res
                .get("response")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(AgyStreamEvent::Done {
                conversation_id: cid,
                response,
            })
        }
        "error" => {
            let msg = v
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| v.get("message").and_then(Value::as_str))
                .unwrap_or("agy stream error");
            Some(AgyStreamEvent::Error(msg.to_string()))
        }
        _ => None,
    }
}

/// Spawn `agy --output-format stream-json ... -p <prompt>` and stream [`AgyStreamEvent`]s over `tx`.
///
/// Dropping or aborting the returned [`JoinHandle`] kills the child process cleanly.
pub fn spawn_agy_stream(
    cfg: AgyRunConfig,
    prompt: String,
    tx: UnboundedSender<AgyStreamEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let args = build_agy_print_args(&cfg, "stream-json", None, &prompt);
        let mut cmd = TokioCommand::new(&cfg.binary);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let msg = if err.kind() == ErrorKind::NotFound {
                    format!("`{}` CLI not found on PATH", cfg.binary)
                } else {
                    format!("failed to start `{}`: {err}", cfg.binary)
                };
                let _ = tx.send(AgyStreamEvent::Error(msg));
                return;
            }
        };

        let Some(stdout) = child.stdout.take() else {
            let _ = tx.send(AgyStreamEvent::Error(
                "failed to capture agy stdout".to_string(),
            ));
            return;
        };

        let mut lines = BufReader::new(stdout).lines();
        let mut saw_terminal = false;
        let mut last_cid: Option<String> = cfg.conversation_id.clone();
        let mut accumulated = String::new();

        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(ev) = parse_agy_stream_line(&line) {
                match &ev {
                    AgyStreamEvent::Init {
                        conversation_id, ..
                    } => {
                        if !conversation_id.is_empty() {
                            last_cid = Some(conversation_id.clone());
                        }
                    }
                    AgyStreamEvent::TextDelta(d) => accumulated.push_str(d),
                    AgyStreamEvent::Done { .. } | AgyStreamEvent::Error(_) => {
                        saw_terminal = true;
                    }
                }
                if tx.send(ev).is_err() {
                    let _ = child.kill().await;
                    return;
                }
            }
        }

        let output = child.wait_with_output().await;
        if !saw_terminal {
            match output {
                Ok(out) if out.status.success() => {
                    let _ = tx.send(AgyStreamEvent::Done {
                        conversation_id: last_cid,
                        response: accumulated,
                    });
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let msg = if stderr.is_empty() {
                        format!("agy exited with status {}", out.status)
                    } else {
                        stderr
                    };
                    let _ = tx.send(AgyStreamEvent::Error(msg));
                }
                Err(err) => {
                    let _ = tx.send(AgyStreamEvent::Error(format!("agy wait failed: {err}")));
                }
            }
        }
    })
}

/// Model entry discovered via `agy models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyModelEntry {
    pub id: String,
    pub label: String,
}

/// Fallback model list when `agy models` is unavailable.
pub fn default_agy_models() -> Vec<AgyModelEntry> {
    vec![
        AgyModelEntry {
            id: "gemini-4-carbon-low".to_string(),
            label: "Gemini Carbon (Low)".to_string(),
        },
        AgyModelEntry {
            id: "gemini-4-carbon-medium".to_string(),
            label: "Gemini Carbon (Medium)".to_string(),
        },
        AgyModelEntry {
            id: "gemini-4-carbon-high".to_string(),
            label: "Gemini Carbon (High)".to_string(),
        },
        AgyModelEntry {
            id: "gemini-4-neon-medium".to_string(),
            label: "Gemini Neon (Medium)".to_string(),
        },
        AgyModelEntry {
            id: "gemini-4-neon-high".to_string(),
            label: "Gemini Neon (High)".to_string(),
        },
    ]
}

/// Parse stdout of `agy models` (`<model_id>\t<Display Label>` lines, skipping non-tab status lines).
pub fn parse_agy_models_output(stdout: &str) -> Vec<AgyModelEntry> {
    stdout
        .lines()
        .filter_map(|line| {
            let (id, label) = line.split_once('\t')?;
            let id = id.trim();
            let label = label.trim();
            if id.is_empty() || label.is_empty() {
                return None;
            }
            Some(AgyModelEntry {
                id: id.to_string(),
                label: label.to_string(),
            })
        })
        .collect()
}

/// Fetch available models from `<binary> models`, falling back to [`default_agy_models`].
pub async fn fetch_agy_models(binary: &str) -> Vec<AgyModelEntry> {
    let mut cmd = TokioCommand::new(binary);
    cmd.arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let res = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await;
    if let Ok(Ok(out)) = res {
        if out.status.success() {
            let parsed = parse_agy_models_output(&String::from_utf8_lossy(&out.stdout));
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    default_agy_models()
}

// ---------------------------------------------------------------------------
// 1b. Shared `q` AI-Leader Chord Bar
// ---------------------------------------------------------------------------

/// Single keybinding option rendered inside the `✦ AI` chord bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiChordItem {
    pub key: &'static str,
    pub label: &'static str,
}

impl AiChordItem {
    pub const fn new(key: &'static str, label: &'static str) -> Self {
        Self { key, label }
    }
}

/// Build the 1-line styled `which-key` AI chord bar replacing the footer hint row while `q` is armed.
pub fn build_ai_chord_bar_line(items: &[AiChordItem]) -> Line<'static> {
    let mut spans = vec![Span::styled(
        " ✦ AI ",
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_MAUVE)
            .add_modifier(Modifier::BOLD),
    )];

    for item in items {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            item.key.to_string(),
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {}", item.label),
            Style::default().fg(theme::MOCHA_SUBTEXT1),
        ));
    }

    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        "Esc",
        Style::default().fg(theme::MOCHA_OVERLAY1),
    ));
    spans.push(Span::styled(
        " Cancel",
        Style::default().fg(theme::MOCHA_OVERLAY0),
    ));

    Line::from(spans)
}

/// Render the `✦ AI` chord bar across `area` (typically the bottom row of the 2-row footer).
pub fn render_ai_chord_bar(area: Rect, buf: &mut Buffer, items: &[AiChordItem]) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let y = area.y + area.height.saturating_sub(1);
    for x in area.x..area.x + area.width {
        buf[(x, y)]
            .set_symbol(" ")
            .set_style(theme::modal_bg_style());
    }
    let line = build_ai_chord_bar_line(items);
    buf.set_line(area.x, y, &line, area.width);
}

// ---------------------------------------------------------------------------
// 1c. Shared Multiline `✦ Draft intent` Modal (`AiIntentModalState`)
// ---------------------------------------------------------------------------

/// Result of handling a key event in [`AiIntentModalState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiIntentOutcome {
    None,
    Submit(String),
    Cancel,
}

/// Centered multiline `✦ <Title>` intent prompt modal for AI drafting / revision.
#[derive(Debug, Clone)]
pub struct AiIntentModalState {
    pub open: bool,
    pub title: String,
    pub subtitle: Option<String>,
    pub input: ViInput,
    pub loading: bool,
    pub loading_label: String,
    pub error: Option<String>,
    pub spinner_tick: usize,
    pending_z: bool,
}

impl Default for AiIntentModalState {
    fn default() -> Self {
        Self {
            open: false,
            title: "Draft with AI".to_string(),
            subtitle: None,
            input: ViInput::new(true, ViMode::Insert),
            loading: false,
            loading_label: "Drafting with AI...".to_string(),
            error: None,
            spinner_tick: 0,
            pending_z: false,
        }
    }
}

impl AiIntentModalState {
    /// Open the modal fresh in Insert mode.
    pub fn open_new(
        &mut self,
        title: impl Into<String>,
        subtitle: Option<String>,
        placeholder: impl Into<String>,
    ) {
        self.open = true;
        self.title = title.into();
        self.subtitle = subtitle;
        self.input = ViInput::new(true, ViMode::Insert).with_placeholder(placeholder);
        self.loading = false;
        self.loading_label = "Drafting with AI...".to_string();
        self.error = None;
        self.spinner_tick = 0;
        self.pending_z = false;
    }

    pub fn start_loading(&mut self, label: impl Into<String>) {
        self.loading = true;
        self.loading_label = label.into();
        self.error = None;
        self.pending_z = false;
    }

    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.loading = false;
        self.error = Some(msg.into());
        self.input.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.loading = false;
        self.error = None;
        self.pending_z = false;
        self.input.clear();
    }

    pub fn tick(&mut self) {
        if self.loading {
            self.spinner_tick = self.spinner_tick.wrapping_add(1);
        }
    }

    pub fn handle_paste(&mut self, text: &str) {
        if self.open && !self.loading {
            self.input.insert_str(text);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AiIntentOutcome {
        if !self.open {
            return AiIntentOutcome::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if self.loading {
            if key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')) {
                self.close();
                return AiIntentOutcome::Cancel;
            }
            return AiIntentOutcome::None;
        }

        if ctrl && key.code == KeyCode::Char('c') {
            self.close();
            return AiIntentOutcome::Cancel;
        }

        if is_submit_key(key) {
            self.pending_z = false;
            return AiIntentOutcome::Submit(self.input.text().trim().to_string());
        }

        if self.input.mode() == ViMode::Normal {
            if self.pending_z {
                self.pending_z = false;
                if key.code == KeyCode::Char('Z') {
                    return AiIntentOutcome::Submit(self.input.text().trim().to_string());
                }
            }
            match key.code {
                KeyCode::Enter => {
                    return AiIntentOutcome::Submit(self.input.text().trim().to_string());
                }
                KeyCode::Char('Z') => {
                    self.pending_z = true;
                    return AiIntentOutcome::None;
                }
                KeyCode::Esc => {
                    self.close();
                    return AiIntentOutcome::Cancel;
                }
                _ => {}
            }
        } else {
            self.pending_z = false;
        }

        match self.input.handle_key(key) {
            ViAction::Submit => AiIntentOutcome::Submit(self.input.text().trim().to_string()),
            ViAction::Escape => {
                self.close();
                AiIntentOutcome::Cancel
            }
            _ => AiIntentOutcome::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 28 || area.height < 9 {
            return None;
        }
        let w = 72u16.min(area.width.saturating_sub(4));
        let h = if self.subtitle.is_some() {
            13u16
        } else {
            11u16
        }
        .min(area.height.saturating_sub(2));
        let rect = centered_fixed_rect(w, h, area);
        Clear.render(rect, buf);

        let border_st = Style::default().fg(theme::MOCHA_MAUVE).bg(Color::Reset);
        let block = Block::default()
            .title(Span::styled(
                format!(" ✦ {} ", self.title),
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Left)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(border_st)
            .style(theme::modal_bg_style());
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.width < 12 || inner.height < 5 {
            return None;
        }

        let pad_x = inner.x + 1;
        let text_w = inner.width.saturating_sub(2);
        let mut y = inner.y;

        if let Some(ref sub) = self.subtitle {
            buf.set_line(
                pad_x,
                y,
                &Line::from(Span::styled(
                    truncate_preview(sub, usize::from(text_w)),
                    theme::subtext_style().bg(Color::Reset),
                )),
                text_w,
            );
            y += 2;
        }

        let footer_y = inner.y + inner.height.saturating_sub(1);

        if self.loading {
            let spin = SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()];
            let mid_y = y + footer_y.saturating_sub(y) / 2;
            buf.set_line(
                pad_x,
                mid_y,
                &Line::from(vec![
                    Span::styled(
                        format!("{spin} ✦ "),
                        Style::default()
                            .fg(theme::MOCHA_MAUVE)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(self.loading_label.clone(), theme::text_style()),
                ]),
                text_w,
            );
            buf.set_line(
                pad_x,
                footer_y,
                &Line::from(vec![
                    Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                    Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
                ]),
                text_w,
            );
            return None;
        }

        let mode_lbl = match self.input.mode() {
            ViMode::Insert => "INSERT",
            ViMode::Normal => "NORMAL",
        };
        buf.set_line(
            pad_x,
            y,
            &Line::from(vec![
                Span::styled(
                    "Intent: ",
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("[{mode_lbl}]"), theme::dim_style()),
            ]),
            text_w,
        );
        y += 1;

        let err_rows = u16::from(self.error.is_some());
        let input_h = footer_y.saturating_sub(y + err_rows).max(1);
        let input_rect = Rect::new(pad_x, y, text_w, input_h);
        let cursor_pos = self.input.render(input_rect, buf, true);

        if let Some(ref err) = self.error {
            let ey = footer_y.saturating_sub(1);
            buf.set_line(
                pad_x,
                ey,
                &Line::from(Span::styled(
                    truncate_preview(err, usize::from(text_w)),
                    theme::error_style(),
                )),
                text_w,
            );
        }

        buf.set_line(
            pad_x,
            footer_y,
            &Line::from(vec![
                Span::styled("C-↵", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(
                    " Draft (empty = auto)  ",
                    theme::key_label_style().bg(Color::Reset),
                ),
                Span::styled("↵", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Newline  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc×2", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
            ]),
            text_w,
        );

        cursor_pos
    }
}

// ---------------------------------------------------------------------------
// 1d. Shared Interactive `agy` + `kmux` Launcher Modal (`AgyModalState`)
// ---------------------------------------------------------------------------

/// Context chip rendered along the top of [`AgyModalState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyContextChip {
    pub label: String,
    pub value: String,
    pub color: Color,
}

impl AgyContextChip {
    pub fn new(label: impl Into<String>, value: impl Into<String>, color: Color) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            color,
        }
    }
}

/// App-supplied context payload passed into [`AgyModalState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgyModalContext {
    pub chips: Vec<AgyContextChip>,
    pub preview_sender: Option<String>,
    pub preview_text: String,
    pub base_prompt: String,
    pub tab_title: String,
    pub cwd: Option<PathBuf>,
}

/// Live `agy` pane discovered via `kmux ls --all --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAgyPane {
    pub session: String,
    pub ws_name: String,
    pub tab_title: String,
    pub cwd: String,
    pub state: String,
}

/// Parse JSON output of `kmux ls --all --json` into live `agy` panes.
pub fn parse_live_agy_panes_json(stdout: &str) -> Vec<LiveAgyPane> {
    let Ok(val) = serde_json::from_str::<Value>(stdout) else {
        return Vec::new();
    };
    let Some(panes) = val.get("panes").and_then(Value::as_array) else {
        return Vec::new();
    };
    panes
        .iter()
        .filter_map(|p| {
            let fg_cmd = p.get("fg_cmd").and_then(Value::as_str).unwrap_or("");
            let live = p.get("live").and_then(Value::as_bool).unwrap_or(true);
            if !live || fg_cmd != "agy" {
                return None;
            }
            let session = p.get("session").and_then(Value::as_str)?.to_string();
            let ws_name = p
                .get("ws_name")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let tab_title = p
                .get("tab_title")
                .and_then(Value::as_str)
                .unwrap_or("agy")
                .to_string();
            let cwd = p
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let attached = p.get("attached").and_then(Value::as_bool).unwrap_or(false);
            let state = p
                .get("state")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| {
                    if attached {
                        "active".to_string()
                    } else {
                        "detached".to_string()
                    }
                });
            Some(LiveAgyPane {
                session,
                ws_name,
                tab_title,
                cwd,
                state,
            })
        })
        .collect()
}

/// Asynchronously discover live `agy` panes via `kmux ls --all --json`.
pub async fn discover_live_agy_panes() -> Vec<LiveAgyPane> {
    let mut cmd = TokioCommand::new("kmux");
    cmd.args(["ls", "--all", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        if out.status.success() {
            return parse_live_agy_panes_json(&String::from_utf8_lossy(&out.stdout));
        }
    }
    Vec::new()
}

/// Destination target for launching or sending a prompt to `agy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyTarget {
    ResumeConversation {
        conversation_id: String,
        label: String,
        detail: String,
        new_tab: bool,
    },
    ExistingPane(LiveAgyPane),
    NewSplit,
    NewTab,
}

impl AgyTarget {
    fn display_label(&self) -> (String, String) {
        match self {
            AgyTarget::ResumeConversation {
                label,
                detail,
                new_tab,
                ..
            } => {
                let kind = if *new_tab { "tab" } else { "split" };
                (format!("✦ Resume ({kind}): {label}"), detail.clone())
            }
            AgyTarget::ExistingPane(p) => (
                format!("Live agy: {} [{}]", p.tab_title, p.ws_name),
                format!("{} · {} ({})", p.session, shorten_home(&p.cwd), p.state),
            ),
            AgyTarget::NewSplit => (
                "New agy split (bottom 40%)".to_string(),
                "kmux split --dir down --bias 40".to_string(),
            ),
            AgyTarget::NewTab => ("New agy tab".to_string(), "kmux new-tab".to_string()),
        }
    }

    fn matches_filter(&self, q: &str) -> bool {
        if q.is_empty() {
            return true;
        }
        let (a, b) = self.display_label();
        a.to_ascii_lowercase().contains(q) || b.to_ascii_lowercase().contains(q)
    }
}

/// Whether `AgyModalState` should send the prompt immediately or pre-fill it as a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyLaunchMode {
    Send,
    ContinueDraft,
}

/// Launch payload produced when the user submits [`AgyModalState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyLaunchRequest {
    pub target: AgyTarget,
    pub mode: AgyLaunchMode,
    pub model: Option<String>,
    pub prompt: String,
    pub tab_title: String,
    pub cwd: Option<PathBuf>,
}

/// Action returned by [`AgyModalState::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyModalAction {
    None,
    Close,
    Launch(Box<AgyLaunchRequest>),
    EditPromptInExternalEditor,
}

/// Active focus section inside [`AgyModalState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgyModalFocus {
    Targets,
    #[default]
    Prompt,
}

/// Interactive `agy` + `kmux` launcher modal shared across `dash-suite` apps.
#[derive(Debug, Clone)]
pub struct AgyModalState {
    pub open: bool,
    pub context: AgyModalContext,
    pub resume_targets: Vec<AgyTarget>,
    pub live_panes: Vec<LiveAgyPane>,
    pub targets: Vec<AgyTarget>,
    pub selected_target: usize,
    pub filter: String,
    pub filtering: bool,
    pub focus: AgyModalFocus,
    pub prompt_input: ViInput,
    pub models: Vec<AgyModelEntry>,
    pub selected_model: Option<String>,
    pub model_picker_open: bool,
    pub model_picker_cursor: usize,
    pub panes_loading: bool,
    pub models_loading: bool,
    pub spinner_tick: usize,
}

impl Default for AgyModalState {
    fn default() -> Self {
        Self {
            open: false,
            context: AgyModalContext::default(),
            resume_targets: Vec::new(),
            live_panes: Vec::new(),
            targets: vec![AgyTarget::NewSplit, AgyTarget::NewTab],
            selected_target: 0,
            filter: String::new(),
            filtering: false,
            focus: AgyModalFocus::Prompt,
            prompt_input: ViInput::new(true, ViMode::Insert)
                .with_placeholder("Optional instruction for agy... (C-↵ send, A-↵ draft)"),
            models: default_agy_models(),
            selected_model: None,
            model_picker_open: false,
            model_picker_cursor: 0,
            panes_loading: false,
            models_loading: false,
            spinner_tick: 0,
        }
    }
}

impl AgyModalState {
    /// Open `AgyModal` populated with app context, defaulting selection to `NewSplit` or `NewTab`.
    pub fn open_with_context(
        &mut self,
        ctx: AgyModalContext,
        default_new_tab: bool,
        resume_targets: Vec<AgyTarget>,
    ) {
        self.open = true;
        self.context = ctx;
        self.resume_targets = resume_targets;
        self.live_panes.clear();
        self.filter.clear();
        self.filtering = false;
        self.focus = AgyModalFocus::Prompt;
        self.prompt_input = ViInput::new(true, ViMode::Insert)
            .with_placeholder("Optional instruction for agy... (C-↵ send, A-↵ draft)");
        self.model_picker_open = false;
        self.model_picker_cursor = 0;
        self.panes_loading = true;
        self.models_loading = true;
        self.rebuild_targets(Some(if default_new_tab {
            AgyTarget::NewTab
        } else {
            AgyTarget::NewSplit
        }));
    }

    pub fn close(&mut self) {
        self.open = false;
        self.model_picker_open = false;
        self.filtering = false;
        self.filter.clear();
    }

    pub fn set_live_panes(&mut self, panes: Vec<LiveAgyPane>) {
        self.panes_loading = false;
        let current = self.selected_target_item().cloned();
        self.live_panes = panes;
        self.rebuild_targets(current);
    }

    pub fn set_models(&mut self, models: Vec<AgyModelEntry>) {
        self.models_loading = false;
        if !models.is_empty() {
            self.models = models;
        }
    }

    pub fn tick(&mut self) {
        if self.open && (self.panes_loading || self.models_loading) {
            self.spinner_tick = self.spinner_tick.wrapping_add(1);
        }
    }

    pub fn handle_paste(&mut self, text: &str) {
        if !self.open || self.model_picker_open {
            return;
        }
        if self.filtering {
            self.filter.push_str(&text.replace(['\r', '\n'], " "));
            self.selected_target = 0;
        } else {
            self.focus = AgyModalFocus::Prompt;
            self.prompt_input.insert_str(text);
        }
    }

    fn rebuild_targets(&mut self, preserve: Option<AgyTarget>) {
        let mut all = Vec::new();
        all.extend(self.resume_targets.clone());
        all.push(AgyTarget::NewSplit);
        all.push(AgyTarget::NewTab);
        for p in &self.live_panes {
            all.push(AgyTarget::ExistingPane(p.clone()));
        }
        self.targets = all;
        if let Some(prev) = preserve {
            if let Some(idx) = self.targets.iter().position(|t| t == &prev) {
                self.selected_target = idx;
                return;
            }
        }
        self.selected_target = self
            .selected_target
            .min(self.targets.len().saturating_sub(1));
    }

    pub fn visible_target_indices(&self) -> Vec<usize> {
        let q = self.filter.trim().to_ascii_lowercase();
        self.targets
            .iter()
            .enumerate()
            .filter(|(_, t)| t.matches_filter(&q))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn selected_target_item(&self) -> Option<&AgyTarget> {
        let vis = self.visible_target_indices();
        let idx = vis
            .get(self.selected_target)
            .copied()
            .or_else(|| vis.first().copied())?;
        self.targets.get(idx)
    }

    fn build_combined_prompt(&self) -> String {
        let user_instr = self.prompt_input.text().trim().to_string();
        let base = self.context.base_prompt.trim();
        match (base.is_empty(), user_instr.is_empty()) {
            (true, true) => String::new(),
            (false, true) => base.to_string(),
            (true, false) => user_instr,
            (false, false) => format!("{base}\n\nUser instruction:\n{user_instr}"),
        }
    }

    fn emit_launch(&mut self, mode: AgyLaunchMode) -> AgyModalAction {
        let target = self
            .selected_target_item()
            .cloned()
            .unwrap_or(AgyTarget::NewSplit);
        let prompt = self.build_combined_prompt();
        let tab_title = if self.context.tab_title.trim().is_empty() {
            "agy".to_string()
        } else {
            self.context.tab_title.clone()
        };
        let req = AgyLaunchRequest {
            target,
            mode,
            model: self.selected_model.clone(),
            prompt,
            tab_title,
            cwd: self.context.cwd.clone(),
        };
        self.close();
        AgyModalAction::Launch(Box::new(req))
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AgyModalAction {
        if !self.open {
            return AgyModalAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // 1. Model Picker sub-overlay
        if self.model_picker_open {
            let total = self.models.len() + 1; // 0 = Default, 1.. = models
            match key.code {
                KeyCode::Esc => {
                    self.model_picker_open = false;
                }
                KeyCode::Char('o') if ctrl => {
                    self.model_picker_open = false;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.model_picker_cursor = (self.model_picker_cursor + 1) % total;
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.model_picker_cursor = (self.model_picker_cursor + total - 1) % total;
                }
                KeyCode::Enter => {
                    if self.model_picker_cursor == 0 {
                        self.selected_model = None;
                    } else if let Some(m) = self.models.get(self.model_picker_cursor - 1) {
                        self.selected_model = Some(m.id.clone());
                    }
                    self.model_picker_open = false;
                }
                _ => {}
            }
            return AgyModalAction::None;
        }

        // 2. Global shortcuts inside AgyModal
        if ctrl && key.code == KeyCode::Char('c') {
            self.close();
            return AgyModalAction::Close;
        }
        if ctrl && key.code == KeyCode::Char('o') {
            self.model_picker_open = true;
            self.model_picker_cursor = self
                .selected_model
                .as_deref()
                .and_then(|id| self.models.iter().position(|m| m.id == id))
                .map(|i| i + 1)
                .unwrap_or(0);
            return AgyModalAction::None;
        }
        if ctrl && key.code == KeyCode::Char('g') {
            return AgyModalAction::EditPromptInExternalEditor;
        }
        if is_submit_key(key) {
            return self.emit_launch(AgyLaunchMode::Send);
        }
        if alt && key.code == KeyCode::Enter {
            return self.emit_launch(AgyLaunchMode::ContinueDraft);
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) && !self.filtering {
            self.focus = match self.focus {
                AgyModalFocus::Targets => {
                    self.prompt_input.set_mode(ViMode::Insert);
                    AgyModalFocus::Prompt
                }
                AgyModalFocus::Prompt => AgyModalFocus::Targets,
            };
            return AgyModalAction::None;
        }

        // 3. Target filter input
        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                    self.selected_target = 0;
                }
                KeyCode::Enter => {
                    self.filtering = false;
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.selected_target = 0;
                }
                KeyCode::Char(c) if !ctrl && !alt => {
                    self.filter.push(c);
                    self.selected_target = 0;
                }
                _ => {}
            }
            return AgyModalAction::None;
        }

        // 4. Focus-specific handling
        match self.focus {
            AgyModalFocus::Targets => {
                let vis_len = self.visible_target_indices().len();
                match key.code {
                    KeyCode::Esc => {
                        if !self.filter.is_empty() {
                            self.filter.clear();
                            self.selected_target = 0;
                        } else {
                            self.close();
                            return AgyModalAction::Close;
                        }
                    }
                    KeyCode::Char('/') => {
                        self.filtering = true;
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        if vis_len > 0 {
                            self.selected_target = (self.selected_target + 1).min(vis_len - 1);
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.selected_target = self.selected_target.saturating_sub(1);
                    }
                    KeyCode::Enter => {
                        self.focus = AgyModalFocus::Prompt;
                        self.prompt_input.set_mode(ViMode::Insert);
                    }
                    _ => {}
                }
                AgyModalAction::None
            }
            AgyModalFocus::Prompt => {
                if key.code == KeyCode::Esc && self.prompt_input.mode() == ViMode::Normal {
                    self.close();
                    return AgyModalAction::Close;
                }
                match self.prompt_input.handle_key(key) {
                    ViAction::Submit => self.emit_launch(AgyLaunchMode::Send),
                    ViAction::Escape => {
                        self.close();
                        AgyModalAction::Close
                    }
                    _ => AgyModalAction::None,
                }
            }
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 36 || area.height < 14 {
            return None;
        }
        let w = 82u16.min(area.width.saturating_sub(4));
        let h = 22u16.min(area.height.saturating_sub(2));
        let rect = centered_fixed_rect(w, h, area);
        Clear.render(rect, buf);

        let model_label = self
            .selected_model
            .as_deref()
            .and_then(|id| self.models.iter().find(|m| m.id == id))
            .map(|m| m.label.as_str())
            .or(self.selected_model.as_deref())
            .unwrap_or("default model");

        let block = Block::default()
            .title(Line::from(vec![
                Span::styled(
                    " ✦ Launch agy ",
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" [{model_label}] "), theme::dim_style()),
            ]))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_MAUVE))
            .style(theme::modal_bg_style());
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.width < 20 || inner.height < 10 {
            return None;
        }

        let pad_x = inner.x + 1;
        let text_w = inner.width.saturating_sub(2);
        let footer_y = inner.y + inner.height.saturating_sub(1);
        let mut y = inner.y;

        // 1. Context chips row
        if !self.context.chips.is_empty() && y < footer_y {
            let mut chip_spans = Vec::new();
            for (i, chip) in self.context.chips.iter().enumerate() {
                if i > 0 {
                    chip_spans.push(Span::raw(" "));
                }
                chip_spans.push(Span::styled(
                    format!(" {}: {} ", chip.label, truncate_preview(&chip.value, 28)),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(chip.color)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            buf.set_line(pad_x, y, &Line::from(chip_spans), text_w);
            y += 1;
        }

        // 2. Context preview excerpt (up to 2 lines)
        if (!self.context.preview_text.trim().is_empty() || self.context.preview_sender.is_some())
            && y + 1 < footer_y
        {
            let mut p_spans = Vec::new();
            if let Some(ref sender) = self.context.preview_sender {
                p_spans.push(Span::styled(
                    format!("{sender}: "),
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            let single = self
                .context
                .preview_text
                .replace(['\r', '\n'], " ")
                .trim()
                .to_string();
            p_spans.push(Span::styled(
                truncate_preview(&single, usize::from(text_w).saturating_sub(4)),
                theme::subtext_style(),
            ));
            buf.set_line(pad_x, y, &Line::from(p_spans), text_w);
            y += 2;
        } else {
            y += 1;
        }

        // 3. Target section header
        let targets_focused = self.focus == AgyModalFocus::Targets && !self.model_picker_open;
        let spin = SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()];
        let target_hdr_style = if targets_focused {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::heading_style()
        };
        let mut hdr_spans = vec![Span::styled("Target", target_hdr_style)];
        if self.panes_loading {
            hdr_spans.push(Span::styled(
                format!("  {spin} scanning kmux panes..."),
                theme::dim_style(),
            ));
        } else if self.filtering {
            hdr_spans.push(Span::styled(
                format!("  /{}▏", self.filter),
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ));
        } else if !self.filter.is_empty() {
            hdr_spans.push(Span::styled(
                format!("  /{}", self.filter),
                Style::default().fg(theme::MOCHA_YELLOW),
            ));
        } else {
            hdr_spans.push(Span::styled("  (/ filter · Tab focus)", theme::dim_style()));
        }
        buf.set_line(pad_x, y, &Line::from(hdr_spans), text_w);
        y += 1;

        let vis = self.visible_target_indices();
        if !vis.is_empty() {
            self.selected_target = self.selected_target.min(vis.len() - 1);
        } else {
            self.selected_target = 0;
        }
        let max_target_rows = usize::from(footer_y.saturating_sub(y + 5)).clamp(2, 6);
        let scroll = self
            .selected_target
            .saturating_sub(max_target_rows.saturating_sub(1));
        for (vis_idx, &real_idx) in vis.iter().enumerate().skip(scroll).take(max_target_rows) {
            if y >= footer_y.saturating_sub(4) {
                break;
            }
            let is_sel = vis_idx == self.selected_target;
            let row_bg = if is_sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            let (lbl, detail) = self.targets[real_idx].display_label();
            let marker = if is_sel { "▶ " } else { "  " };
            let line = Line::from(vec![
                Span::styled(
                    marker,
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    lbl,
                    if is_sel {
                        Style::default()
                            .fg(theme::MOCHA_TEXT)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        theme::text_style().bg(row_bg)
                    },
                ),
                Span::styled(format!("  {detail}"), theme::dim_style().bg(row_bg)),
            ]);
            for x in pad_x..pad_x + text_w {
                buf[(x, y)].set_symbol(" ").set_bg(row_bg);
            }
            buf.set_line(pad_x, y, &line, text_w);
            y += 1;
        }
        y += 1;

        // 4. Prompt section
        let prompt_focused = self.focus == AgyModalFocus::Prompt && !self.model_picker_open;
        let mode_lbl = match self.prompt_input.mode() {
            ViMode::Insert => "INSERT",
            ViMode::Normal => "NORMAL",
        };
        if y < footer_y {
            buf.set_line(
                pad_x,
                y,
                &Line::from(vec![
                    Span::styled(
                        "Instruction ",
                        if prompt_focused {
                            Style::default()
                                .fg(theme::MOCHA_MAUVE)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            theme::heading_style()
                        },
                    ),
                    Span::styled(format!("[{mode_lbl}]"), theme::dim_style()),
                ]),
                text_w,
            );
            y += 1;
        }

        let prompt_h = footer_y.saturating_sub(y).max(1);
        let prompt_rect = Rect::new(pad_x, y, text_w, prompt_h);
        let mut cursor_pos = self.prompt_input.render(prompt_rect, buf, prompt_focused);

        // 5. Footer hints
        buf.set_line(
            pad_x,
            footer_y,
            &Line::from(vec![
                Span::styled("C-↵", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Send  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("A-↵", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Draft  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Tab", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Focus  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("C-o", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Model  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("C-g", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Editor  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc×2", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
            ]),
            text_w,
        );

        // 6. Optional inline Model Picker sub-overlay
        if self.model_picker_open {
            cursor_pos = None;
            let mp_h = ((self.models.len() + 4) as u16).clamp(7, area.height.saturating_sub(4));
            let mp_w = 54u16.min(area.width.saturating_sub(6));
            let mp_rect = centered_fixed_rect(mp_w, mp_h, area);
            Clear.render(mp_rect, buf);
            let mp_block = Block::default()
                .title(Span::styled(
                    " ✦ Select agy Model ",
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme::MOCHA_MAUVE))
                .style(theme::modal_bg_style());
            let mp_inner = mp_block.inner(mp_rect);
            mp_block.render(mp_rect, buf);

            if mp_inner.height >= 2 && mp_inner.width >= 10 {
                let list_h = usize::from(mp_inner.height.saturating_sub(1));
                let mp_scroll = self
                    .model_picker_cursor
                    .saturating_sub(list_h.saturating_sub(1));
                let mut rows: Vec<(String, String, bool)> = vec![(
                    "Default model".to_string(),
                    "(agy default)".to_string(),
                    self.selected_model.is_none(),
                )];
                for m in &self.models {
                    let active = self.selected_model.as_deref() == Some(m.id.as_str());
                    rows.push((m.label.clone(), m.id.clone(), active));
                }
                for (i, (label, id, active)) in rows.iter().enumerate().skip(mp_scroll).take(list_h)
                {
                    let ry = mp_inner.y + (i - mp_scroll) as u16;
                    let sel = i == self.model_picker_cursor;
                    let bg = if sel {
                        theme::MOCHA_SURFACE0
                    } else {
                        Color::Reset
                    };
                    for x in mp_inner.x..mp_inner.x + mp_inner.width {
                        buf[(x, ry)].set_symbol(" ").set_bg(bg);
                    }
                    let line = Line::from(vec![
                        Span::styled(
                            if *active { "● " } else { "  " },
                            Style::default().fg(theme::MOCHA_GREEN).bg(bg),
                        ),
                        Span::styled(
                            label.clone(),
                            Style::default()
                                .fg(theme::MOCHA_TEXT)
                                .bg(bg)
                                .add_modifier(if sel {
                                    Modifier::BOLD
                                } else {
                                    Modifier::empty()
                                }),
                        ),
                        Span::styled(format!("  {id}"), theme::dim_style().bg(bg)),
                    ]);
                    buf.set_line(mp_inner.x + 1, ry, &line, mp_inner.width.saturating_sub(2));
                }
                let mp_fy = mp_inner.y + mp_inner.height.saturating_sub(1);
                buf.set_line(
                    mp_inner.x + 1,
                    mp_fy,
                    &Line::from(vec![
                        Span::styled("j/k", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Move  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("↵", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Select  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Back", theme::key_label_style().bg(Color::Reset)),
                    ]),
                    mp_inner.width.saturating_sub(2),
                );
            }
        }

        cursor_pos
    }
}

/// Build the `agy` CLI invocation args for an [`AgyLaunchRequest`].
///
/// Uses `-i=<prompt>` so prompts starting with `-` are never parsed as flags.
pub fn build_agy_launch_cmd_args(req: &AgyLaunchRequest) -> Vec<String> {
    let mut agy_args = vec!["agy".to_string()];
    if let AgyTarget::ResumeConversation {
        ref conversation_id,
        ..
    } = req.target
    {
        agy_args.push("--conversation".to_string());
        agy_args.push(conversation_id.clone());
    }
    if let Some(m) = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        agy_args.push("--model".to_string());
        agy_args.push(m.to_string());
    }
    if req.mode == AgyLaunchMode::Send && !req.prompt.trim().is_empty() {
        agy_args.push(format!("-i={}", req.prompt));
    }
    agy_args
}

/// Wrap `text` in terminal bracketed-paste markers (`ESC[200~ ... ESC[201~`), stripping any
/// embedded `ESC[201~` end sequences so multiline or leading-dash prompts stay atomic.
pub fn encode_bracketed_paste(text: &str) -> String {
    let sanitized = text.replace("\x1b[201~", "");
    format!("\x1b[200~{sanitized}\x1b[201~")
}

/// Pipe `text` into a live `kmux` pane via stdin as a bracketed paste so multiline and
/// leading-dash prompts are absorbed cleanly without premature submission or argparse issues.
///
/// When `press_enter` is `true`, waits briefly (~120ms) for the interactive `agy` TUI to
/// process the paste, then sends `\r` to submit.
pub fn send_bracketed_paste_to_kmux(
    session: &str,
    text: &str,
    press_enter: bool,
) -> (bool, String) {
    use std::io::Write;

    let payload = encode_bracketed_paste(text);
    let mut child = match Command::new("kmux")
        .args(["send", session])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => return (false, format!("failed to run kmux: {err}")),
    };

    if let Some(mut stdin) = child.stdin.take() {
        if let Err(err) = stdin.write_all(payload.as_bytes()) {
            let _ = child.kill();
            return (false, format!("failed to write to kmux send: {err}"));
        }
    }

    match child.wait_with_output() {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return (
                false,
                if err.is_empty() {
                    format!("kmux send exited with status {}", out.status)
                } else {
                    format!("kmux send failed: {err}")
                },
            );
        }
        Err(err) => return (false, format!("failed to wait on kmux send: {err}")),
    }

    if press_enter {
        std::thread::sleep(Duration::from_millis(120));
        let mut enter_child = match Command::new("kmux")
            .args(["send", session])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(err) => return (false, format!("failed to submit via kmux: {err}")),
        };
        if let Some(mut stdin) = enter_child.stdin.take() {
            let _ = stdin.write_all(b"\r");
        }
        match enter_child.wait_with_output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return (
                    false,
                    if err.is_empty() {
                        format!("kmux send submit exited with status {}", out.status)
                    } else {
                        format!("kmux send submit failed: {err}")
                    },
                );
            }
            Err(err) => return (false, format!("failed to wait on kmux send submit: {err}")),
        }
    }

    (true, String::new())
}

/// Execute an [`AgyLaunchRequest`] via `kmux` (`split`, `new-tab`, or `send`).
///
/// Returns `(ok, status_message)` suitable for displaying in a TUI toast.
pub fn execute_agy_launch(req: &AgyLaunchRequest) -> (bool, String) {
    match &req.target {
        AgyTarget::ExistingPane(pane) => {
            let press_enter = req.mode == AgyLaunchMode::Send;
            let (ok, err) = send_bracketed_paste_to_kmux(&pane.session, &req.prompt, press_enter);
            if ok {
                let verb = if press_enter {
                    "Sent prompt to"
                } else {
                    "Pre-filled draft in"
                };
                (true, format!("{verb} agy pane {}", pane.tab_title))
            } else {
                (false, err)
            }
        }
        AgyTarget::NewSplit | AgyTarget::NewTab | AgyTarget::ResumeConversation { .. } => {
            let is_tab = matches!(
                req.target,
                AgyTarget::NewTab | AgyTarget::ResumeConversation { new_tab: true, .. }
            );
            let mut cmd = Command::new("kmux");
            if is_tab {
                cmd.arg("new-tab");
                if !req.tab_title.trim().is_empty() {
                    cmd.arg("--title").arg(&req.tab_title);
                }
            } else {
                cmd.args(["split", "--dir", "down", "--bias", "40"]);
            }
            if let Some(ref cwd) = req.cwd {
                cmd.arg("--cwd").arg(cwd);
            }
            if req.mode == AgyLaunchMode::ContinueDraft && !req.prompt.trim().is_empty() {
                cmd.arg("--json");
            }
            cmd.arg("--");
            cmd.args(build_agy_launch_cmd_args(req));
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            match cmd.output() {
                Ok(out) if out.status.success() => {
                    if req.mode == AgyLaunchMode::ContinueDraft && !req.prompt.trim().is_empty() {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        if let Ok(v) = serde_json::from_str::<Value>(&stdout) {
                            if let Some(sess) = v.get("session").and_then(Value::as_str) {
                                let sess = sess.to_string();
                                let draft = req.prompt.clone();
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_millis(1200));
                                    let _ = send_bracketed_paste_to_kmux(&sess, &draft, false);
                                });
                            }
                        }
                    }
                    let dest = if is_tab { "new kmux tab" } else { "kmux split" };
                    let verb = if req.mode == AgyLaunchMode::ContinueDraft {
                        "Opened agy draft in"
                    } else {
                        "Launched agy in"
                    };
                    (true, format!("{verb} {dest}"))
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    (
                        false,
                        if err.is_empty() {
                            format!("kmux exited with status {}", out.status)
                        } else {
                            format!("kmux failed: {err}")
                        },
                    )
                }
                Err(err) => (false, format!("failed to run kmux: {err}")),
            }
        }
    }
}

/// Helper to launch a one-shot `agy --conversation <cid>` directly in a `kmux` split or tab.
pub fn resume_agy_conversation_in_kmux(
    conversation_id: &str,
    model: Option<String>,
    tab_title: impl Into<String>,
    new_tab: bool,
) -> (bool, String) {
    let req = AgyLaunchRequest {
        target: AgyTarget::ResumeConversation {
            conversation_id: conversation_id.to_string(),
            label: "Conversation".to_string(),
            detail: String::new(),
            new_tab,
        },
        mode: AgyLaunchMode::ContinueDraft,
        model,
        prompt: String::new(),
        tab_title: tab_title.into(),
        cwd: None,
    };
    execute_agy_launch(&req)
}

fn shorten_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Some(hs) = home.to_str() {
            if let Some(rest) = path.strip_prefix(hs) {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

fn truncate_preview(s: &str, max_width: usize) -> String {
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max_width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_agy_print_args_and_launch_args_use_equals_form_for_leading_dash_safety() {
        let cfg = AgyRunConfig {
            binary: "agy".to_string(),
            model: Some("gemini-4-carbon-low".to_string()),
            effort: Some("low".to_string()),
            timeout_secs: 30,
            conversation_id: Some("cid-123".to_string()),
            disable_slash_commands: true,
        };
        let args = build_agy_print_args(&cfg, "json", Some("{}"), "summarize this");
        assert_eq!(args.last().map(String::as_str), Some("-p=summarize this"));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.contains(&"--print-timeout".to_string()));
        assert!(args.contains(&"30s".to_string()));
        assert!(args.contains(&"--conversation".to_string()));

        // Leading-dash Markdown bullet prompt stays safely bound via `-p=...` and `-i=...`
        let dash_prompt = "- item one\n- item two";
        let dash_print = build_agy_print_args(&cfg, "json", None, dash_prompt);
        assert_eq!(
            dash_print.last().map(String::as_str),
            Some("-p=- item one\n- item two")
        );

        let launch_req = AgyLaunchRequest {
            target: AgyTarget::NewSplit,
            mode: AgyLaunchMode::Send,
            model: Some("gemini-4-carbon-low".to_string()),
            prompt: dash_prompt.to_string(),
            tab_title: "agy".to_string(),
            cwd: None,
        };
        let launch_args = build_agy_launch_cmd_args(&launch_req);
        assert_eq!(
            launch_args.last().map(String::as_str),
            Some("-i=- item one\n- item two")
        );
    }

    #[test]
    fn encode_bracketed_paste_strips_embedded_end_markers() {
        let raw = "- line 1\nline 2 \x1b[201~injected\x1b[201~ tail";
        let encoded = encode_bracketed_paste(raw);
        assert!(encoded.starts_with("\x1b[200~"));
        assert!(encoded.ends_with("\x1b[201~"));
        let inner = &encoded["\x1b[200~".len()..encoded.len() - "\x1b[201~".len()];
        assert!(!inner.contains("\x1b[201~"));
        assert_eq!(inner, "- line 1\nline 2 injected tail");
    }

    #[test]
    fn parse_agy_json_envelope_and_helpers_handle_fences_and_errors() {
        let raw = r#"{"conversation_id":"abc-1","status":"SUCCESS","response":"Hello!","structured_output":{"query":"is:unread"}}"#;
        let parsed = parse_agy_json_envelope(raw).unwrap();
        assert_eq!(parsed.conversation_id.as_deref(), Some("abc-1"));
        assert_eq!(parsed.response, "Hello!");
        assert_eq!(
            parsed.structured_output.unwrap()["query"],
            Value::String("is:unread".to_string())
        );

        assert_eq!(strip_code_fences("```json\n{\"a\": 1}\n```"), "{\"a\": 1}");
        assert_eq!(
            extract_json_object_slice("Here it is: {\"a\": \"b}c\"} done"),
            Some("{\"a\": \"b}c\"}")
        );

        let err_raw = r#"{"status":"ERROR","error":"quota exceeded"}"#;
        assert!(parse_agy_json_envelope(err_raw).is_err());
    }

    #[test]
    fn parse_agy_stream_line_parses_init_delta_and_result() {
        let init = parse_agy_stream_line(
            r#"{"event":"init","conversation_id":"c-99","init":{"model":"gemini-4-carbon-low"}}"#,
        );
        assert_eq!(
            init,
            Some(AgyStreamEvent::Init {
                conversation_id: "c-99".to_string(),
                model: Some("gemini-4-carbon-low".to_string()),
            })
        );

        let delta = parse_agy_stream_line(
            r#"{"event":"step_update","step_update":{"conversation_id":"c-99","step_type":"agent_response","state":"ACTIVE","text_delta":"Hello "}}"#,
        );
        assert_eq!(delta, Some(AgyStreamEvent::TextDelta("Hello ".to_string())));

        let done = parse_agy_stream_line(
            r#"{"event":"result","result":{"conversation_id":"c-99","status":"SUCCESS","response":"Hello world"}}"#,
        );
        assert_eq!(
            done,
            Some(AgyStreamEvent::Done {
                conversation_id: Some("c-99".to_string()),
                response: "Hello world".to_string(),
            })
        );
    }

    #[test]
    fn parse_agy_models_and_live_kmux_panes() {
        let models_out = "Fetching available models...\ngemini-4-carbon-low\tGemini Carbon (Low)\ngemini-4-neon-high\tGemini Neon (High)\n";
        let models = parse_agy_models_output(models_out);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-carbon-low");
        assert_eq!(models[0].label, "Gemini Carbon (Low)");

        let kmux_json = r#"{"ok":true,"panes":[
            {"ws_name":"main","tab_title":"agy-work","session":"kmux_1_p2","cwd":"/tmp","fg_cmd":"agy","live":true,"attached":true},
            {"ws_name":"main","tab_title":"gmail-dash","session":"kmux_1_p1","cwd":"/tmp","fg_cmd":"gmail-dash","live":true,"attached":true}
        ]}"#;
        let panes = parse_live_agy_panes_json(kmux_json);
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].session, "kmux_1_p2");
        assert_eq!(panes[0].state, "active");
    }

    #[test]
    fn chord_bar_intent_modal_and_agy_modal_interactions() {
        // Chord bar renders purple badge and items
        let area = Rect::new(0, 0, 80, 1);
        let mut buf = Buffer::empty(area);
        render_ai_chord_bar(
            area,
            &mut buf,
            &[
                AiChordItem::new("s", "Summarize"),
                AiChordItem::new("r", "Reply"),
            ],
        );
        let row: String = (0..80).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains("✦ AI"));
        assert!(row.contains("Summarize"));
        assert!(row.contains("Cancel"));

        // Intent modal submits on C-↵ and cancels on Esc×2
        let mut intent = AiIntentModalState::default();
        intent.open_new("Draft Reply", Some("Re: Launch".into()), "Type intent...");
        intent.handle_paste("Accept and propose Tuesday");
        assert_eq!(
            intent.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            AiIntentOutcome::Submit("Accept and propose Tuesday".to_string())
        );

        // AgyModal toggles model picker on C-o, sends on C-↵, drafts on A-↵, opens editor on C-g
        let mut agy = AgyModalState::default();
        agy.open_with_context(
            AgyModalContext {
                chips: vec![AgyContextChip::new("Doc", "Spec", theme::MOCHA_BLUE)],
                preview_sender: None,
                preview_text: "Spec summary".to_string(),
                base_prompt: "Context here".to_string(),
                tab_title: "agy: Spec".to_string(),
                cwd: None,
            },
            true,
            vec![],
        );
        assert_eq!(agy.selected_target_item(), Some(&AgyTarget::NewTab));
        assert_eq!(
            agy.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            AgyModalAction::EditPromptInExternalEditor
        );
        agy.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(agy.model_picker_open);
        agy.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        agy.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!agy.model_picker_open);
        assert!(agy.selected_model.is_some());

        agy.handle_paste("Summarize risks");
        match agy.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)) {
            AgyModalAction::Launch(req) => {
                assert_eq!(req.mode, AgyLaunchMode::ContinueDraft);
                assert_eq!(req.target, AgyTarget::NewTab);
                assert!(req.prompt.contains("Context here"));
                assert!(req.prompt.contains("Summarize risks"));
            }
            other => panic!("expected Launch, got {other:?}"),
        }
    }
}
