//! Shared Google OAuth 2.0 PKCE authentication and unified credential store for `dash-suite`.
//!
//! Stores Google OAuth credentials (`client_secret.json` and `token.json`) in a single
//! unified directory shared across Google-backed `dash-suite` apps (`gmail-dash`, `drive-dash`):
//! - Default account: `$XDG_CONFIG_HOME/dash-suite/google/`
//! - Named account: `$XDG_CONFIG_HOME/dash-suite/google/accounts/<account>/`
//!
//! Automatically migrates (moves) legacy credentials from `$XDG_CONFIG_HOME/gmail-dash/`
//! on first resolution while preserving `0700`/`0600` Unix permissions.

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use url::Url;

pub const SCOPE_GMAIL_MODIFY: &str = "https://www.googleapis.com/auth/gmail.modify";
pub const SCOPE_GMAIL_SETTINGS_BASIC: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
pub const SCOPE_CALENDAR: &str = "https://www.googleapis.com/auth/calendar";
pub const SCOPE_CALENDAR_EVENTS: &str = "https://www.googleapis.com/auth/calendar.events";
pub const SCOPE_DRIVE: &str = "https://www.googleapis.com/auth/drive";
pub const SCOPE_DOCUMENTS: &str = "https://www.googleapis.com/auth/documents";
pub const SCOPE_SPREADSHEETS: &str = "https://www.googleapis.com/auth/spreadsheets";
pub const SCOPE_CONTACTS_READONLY: &str = "https://www.googleapis.com/auth/contacts.readonly";
pub const SCOPE_CONTACTS_OTHER_READONLY: &str =
    "https://www.googleapis.com/auth/contacts.other.readonly";

pub const DEFAULT_OAUTH_PORT: u16 = 8765;
const DEFAULT_AUTH_URI: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// Sanitize a named account identifier so it is safe as a directory component.
pub fn sanitize_account_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Expand a leading `~/` against the user's home directory.
pub fn expand_tilde(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix("~/") {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest);
            }
        }
    }
    path.to_path_buf()
}

/// Unified Google OAuth credential paths shared by `gmail-dash` and `drive-dash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleAuthPaths {
    pub account: Option<String>,
    pub dir: PathBuf,
    pub client_secret_file: PathBuf,
    pub token_file: PathBuf,
    pub legacy_gmail_dir: PathBuf,
}

impl GoogleAuthPaths {
    /// Resolve unified Google auth paths from `$XDG_CONFIG_HOME` (or `~/.config`) and
    /// automatically move any legacy `gmail-dash` OAuth credentials into place.
    pub fn resolve(account: Option<&str>) -> Result<Self> {
        let home = dirs::home_dir().context("could not determine home directory")?;
        let xdg_config = env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let paths = Self::from_xdg_config(xdg_config, account);
        let _ = paths.migrate_from_legacy_gmail();
        Ok(paths)
    }

    /// Construct unified Google auth paths from an explicit `xdg_config` root (useful for tests).
    pub fn from_xdg_config(xdg_config: PathBuf, account: Option<&str>) -> Self {
        let clean_account = account
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
            .map(sanitize_account_name);

        let (dir, legacy_gmail_dir) = match &clean_account {
            Some(acct) => (
                xdg_config
                    .join("dash-suite")
                    .join("google")
                    .join("accounts")
                    .join(acct),
                xdg_config.join("gmail-dash").join("accounts").join(acct),
            ),
            None => (
                xdg_config.join("dash-suite").join("google"),
                xdg_config.join("gmail-dash"),
            ),
        };

        let client_secret_file = dir.join("client_secret.json");
        let token_file = dir.join("token.json");

        Self {
            account: clean_account,
            dir,
            client_secret_file,
            token_file,
            legacy_gmail_dir,
        }
    }

    /// Ensure the credential directory exists with strict `0700` permissions on Unix.
    pub fn ensure_dir(&self) -> Result<()> {
        ensure_secret_dir(&self.dir)
    }

    /// Resolve effective `client_secret.json` path given an optional config override.
    pub fn resolved_client_secret_path(&self, override_path: Option<&Path>) -> PathBuf {
        match override_path {
            Some(p) => expand_tilde(p),
            None => self.client_secret_file.clone(),
        }
    }

    /// Move legacy `client_secret.json` and `token.json` from `$XDG_CONFIG_HOME/gmail-dash`
    /// into `$XDG_CONFIG_HOME/dash-suite/google` if present and not already migrated.
    ///
    /// Returns the number of files migrated.
    pub fn migrate_from_legacy_gmail(&self) -> Result<usize> {
        let mut migrated = 0usize;
        for name in ["client_secret.json", "token.json"] {
            let legacy = self.legacy_gmail_dir.join(name);
            let dest = self.dir.join(name);
            if !dest.exists() && legacy.exists() && legacy.is_file() {
                self.ensure_dir()?;
                move_secret_file(&legacy, &dest)?;
                migrated += 1;
            }
        }
        Ok(migrated)
    }
}

fn move_secret_file(src: &Path, dst: &Path) -> Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dst, fs::Permissions::from_mode(0o600)).with_context(|| {
                    format!("failed to set 0600 permissions on {}", dst.display())
                })?;
            }
            Ok(())
        }
        Err(_) => {
            // Cross-device fallback: atomic write with 0600 perms, then remove legacy file.
            let bytes = fs::read(src)
                .with_context(|| format!("failed to read legacy secret {}", src.display()))?;
            write_secret_file(dst, &bytes)?;
            fs::remove_file(src)
                .with_context(|| format!("failed to remove legacy secret {}", src.display()))?;
            Ok(())
        }
    }
}

/// Return `true` when `granted` directly matches or is a strict superset of `required`.
pub fn scope_satisfies(granted: &str, required: &str) -> bool {
    granted == required || (granted == SCOPE_CALENDAR && required == SCOPE_CALENDAR_EVENTS)
}

/// Merge requested OAuth scopes with any existing granted scopes, preserving order and deduplicating.
pub fn merge_scopes(requested: &[String], existing: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for s in requested.iter().chain(existing.iter()) {
        let trimmed = s.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            merged.push(trimmed.to_string());
        }
    }
    merged
}

#[derive(Debug, Clone, Deserialize)]
struct ClientSecretWrapper {
    installed: Option<ClientCredentials>,
    web: Option<ClientCredentials>,
}

/// Google OAuth 2.0 client credentials parsed from `client_secret.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct ClientCredentials {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default = "default_auth_uri")]
    pub auth_uri: String,
    #[serde(default = "default_token_uri")]
    pub token_uri: String,
}

fn default_auth_uri() -> String {
    DEFAULT_AUTH_URI.to_string()
}

fn default_token_uri() -> String {
    DEFAULT_TOKEN_URI.to_string()
}

impl ClientCredentials {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read OAuth client secret file at {} (download Desktop OAuth credentials from Google Cloud Console)",
                path.display()
            )
        })?;
        parse_client_credentials_json(&raw).with_context(|| {
            format!(
                "failed to parse OAuth client secret JSON {}",
                path.display()
            )
        })
    }
}

/// Parse Google OAuth 2.0 client credentials from standard `{"installed": {...}}` or
/// `{"web": {...}}` JSON.
pub fn parse_client_credentials_json(raw_json: &str) -> Result<ClientCredentials> {
    let wrapper: ClientSecretWrapper =
        serde_json::from_str(raw_json.trim()).context("invalid OAuth client secret JSON")?;
    let creds = wrapper
        .installed
        .or(wrapper.web)
        .ok_or_else(|| anyhow!("client secret JSON missing 'installed' or 'web' section"))?;
    if creds.client_id.trim().is_empty() {
        bail!("client secret JSON has an empty client_id");
    }
    Ok(creds)
}

/// Validate raw Google OAuth client JSON and save it to `auth_paths.client_secret_file`
/// with `0600` file permissions and `0700` parent directory permissions on Unix.
pub fn save_client_credentials_from_json(
    auth_paths: &GoogleAuthPaths,
    raw_json: &str,
) -> Result<(PathBuf, ClientCredentials)> {
    let creds = parse_client_credentials_json(raw_json)?;
    auth_paths.ensure_dir()?;
    let dest = auth_paths.client_secret_file.clone();
    write_secret_file(&dest, raw_json.trim().as_bytes())?;
    Ok((dest, creds))
}

/// Validate a `client_id` + `client_secret` pair, format as a standard Google Desktop OAuth JSON,
/// and save to `auth_paths.client_secret_file` with `0600` perms (`0700` parent dir).
pub fn save_client_credentials_from_pair(
    auth_paths: &GoogleAuthPaths,
    client_id: &str,
    client_secret: &str,
) -> Result<PathBuf> {
    let id = client_id.trim();
    let secret = client_secret.trim();
    if id.is_empty() {
        bail!("Client ID cannot be empty");
    }
    if secret.is_empty() {
        bail!("Client Secret cannot be empty");
    }

    let payload = serde_json::json!({
        "installed": {
            "client_id": id,
            "client_secret": secret,
            "auth_uri": DEFAULT_AUTH_URI,
            "token_uri": DEFAULT_TOKEN_URI,
            "auth_provider_x509_cert_url": "https://www.googleapis.com/oauth2/v1/certs",
            "redirect_uris": ["http://localhost", "http://127.0.0.1"]
        }
    });
    let json = serde_json::to_string_pretty(&payload)
        .context("failed to serialize OAuth client credentials")?;
    auth_paths.ensure_dir()?;
    let dest = auth_paths.client_secret_file.clone();
    write_secret_file(&dest, json.as_bytes())?;
    Ok(dest)
}

pub fn ensure_secret_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create config directory {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to set 0700 permissions on {}", dir.display()))?;
    }
    Ok(())
}

/// Parse either a full OAuth redirect URL (e.g. `http://127.0.0.1:8765/?state=...&code=...`)
/// or a raw authorization code pasted by the user.
pub fn parse_redirect_input(input: &str, expected_state: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("redirect URL or authorization code cannot be empty");
    }

    let maybe_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(Url::parse(trimmed).context("invalid redirect URL")?)
    } else if trimmed.starts_with("/?") || trimmed.starts_with('?') {
        let suffix = if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!("/{trimmed}")
        };
        Some(Url::parse(&format!("http://127.0.0.1{suffix}")).context("invalid redirect query")?)
    } else {
        None
    };

    if let Some(url) = maybe_url {
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        if let Some(err) = params.get("error") {
            if let Some(desc) = params.get("error_description") {
                bail!("OAuth authorization error: {err} ({desc})");
            }
            bail!("OAuth authorization error: {err}");
        }
        if let Some(state) = params.get("state") {
            if !expected_state.is_empty() && state != expected_state {
                bail!("OAuth state mismatch (redirect URL may be from an earlier login attempt)");
            }
        }
        let code = params
            .get("code")
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .ok_or_else(|| anyhow!("redirect URL is missing the 'code' query parameter"))?;
        return Ok(code.to_string());
    }

    if trimmed.chars().any(char::is_whitespace) {
        bail!("paste either the full redirect URL (http://127.0.0.1:...) or a single authorization code");
    }

    Ok(trimmed.to_string())
}

/// OAuth tokens persisted to `$XDG_CONFIG_HOME/dash-suite/google/token.json` with `0600` permissions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_type: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl StoredToken {
    pub fn is_expired(&self) -> bool {
        Utc::now() + Duration::seconds(60) >= self.expires_at
    }

    pub fn granted_scopes(&self) -> Vec<String> {
        self.scope
            .as_deref()
            .map(|s| s.split_whitespace().map(ToString::to_string).collect())
            .unwrap_or_default()
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.scope
            .as_deref()
            .map(|s| {
                s.split_whitespace()
                    .any(|part| scope_satisfies(part, scope))
            })
            .unwrap_or(false)
    }

    pub fn has_all_scopes(&self, scopes: &[String]) -> bool {
        scopes.iter().all(|s| self.has_scope(s))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read OAuth token file {} — run `--login` first",
                path.display()
            )
        })?;
        serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse OAuth token JSON {}", path.display()))
    }

    /// Save token JSON atomically with strict `0600` permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            ensure_secret_dir(parent)?;
        }
        let json = serde_json::to_string_pretty(self).context("failed to serialize OAuth token")?;
        write_secret_file(path, json.as_bytes())
    }
}

fn write_secret_file(path: &Path, content: &[u8]) -> Result<()> {
    let mut nonce = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut nonce);
    let suffix = URL_SAFE_NO_PAD.encode(nonce);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), suffix));
    fs::write(&tmp, content)
        .with_context(|| format!("failed to write temporary secret file {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set 0600 permissions on {}", tmp.display()))?;
    }
    fs::rename(&tmp, path).with_context(|| {
        format!(
            "failed to move secret file into place at {}",
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set 0600 permissions on {}", path.display()))?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default = "default_bearer")]
    token_type: String,
    #[serde(default = "default_expires_in")]
    expires_in: i64,
    #[serde(default)]
    scope: Option<String>,
}

fn default_bearer() -> String {
    "Bearer".to_string()
}

fn default_expires_in() -> i64 {
    3600
}

/// Generate a high-entropy PKCE code verifier (RFC 7636).
pub fn generate_code_verifier() -> String {
    let mut bytes = [0u8; 64];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Compute the PKCE `S256` code challenge for a verifier.
pub fn compute_code_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// Generate a random OAuth `state` parameter.
pub fn generate_state() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Build the Google OAuth 2.0 authorization URL with PKCE (`S256`) and incremental scopes.
pub fn build_auth_url(
    creds: &ClientCredentials,
    redirect_uri: &str,
    scopes: &[String],
    code_challenge: &str,
    state: &str,
) -> Result<String> {
    let mut url = Url::parse(&creds.auth_uri).context("invalid auth_uri")?;
    url.query_pairs_mut()
        .append_pair("client_id", &creds.client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", &scopes.join(" "))
        .append_pair("access_type", "offline")
        .append_pair("include_granted_scopes", "true")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state);
    Ok(url.to_string())
}

/// An active OAuth 2.0 PKCE loopback login session with an already-bound listener.
///
/// Dropping `PendingLoginSession` (or its `wait_and_complete` future) cleanly closes
/// the loopback TCP listener so callers can cancel an in-progress login at any time.
pub struct PendingLoginSession {
    app_name: String,
    creds: ClientCredentials,
    token_file: PathBuf,
    listener: TcpListener,
    port: u16,
    redirect_uri: String,
    scopes: Vec<String>,
    verifier: String,
    expected_state: String,
    auth_url: String,
    ssh_tunnel_cmd: String,
}

impl PendingLoginSession {
    pub fn auth_url(&self) -> &str {
        &self.auth_url
    }

    pub fn ssh_tunnel_cmd(&self) -> &str {
        &self.ssh_tunnel_cmd
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// Await either the loopback HTTP callback OR a manually pasted redirect URL/code
    /// delivered over `manual_rx`, then exchange the code using the session's PKCE verifier,
    /// save `token.json` with `0600` permissions, and return the `StoredToken`.
    pub async fn wait_and_complete_with_manual(
        self,
        manual_rx: tokio::sync::oneshot::Receiver<String>,
    ) -> Result<StoredToken> {
        let expected_state = self.expected_state.as_str();
        let app_name = self.app_name.as_str();
        let manual_fut = async move {
            match manual_rx.await {
                Ok(raw_input) => parse_redirect_input(&raw_input, expected_state),
                Err(_) => std::future::pending().await,
            }
        };

        let code = tokio::select! {
            cb = wait_for_oauth_callback(&self.listener, expected_state, app_name) => cb?,
            manual = manual_fut => manual?,
        };

        let http = reqwest::Client::new();
        let mut token = exchange_code_for_token(
            &http,
            &self.creds,
            &code,
            &self.verifier,
            &self.redirect_uri,
        )
        .await?;

        // Preserve any previous refresh token if Google omitted it on incremental re-auth.
        if token.refresh_token.is_none() {
            if let Ok(prev) = StoredToken::load(&self.token_file) {
                token.refresh_token = prev.refresh_token;
            }
        }
        token.save(&self.token_file)?;
        Ok(token)
    }

    /// Await the single OAuth loopback callback, exchange the authorization code for tokens,
    /// save `token.json` with `0600` permissions, and return the `StoredToken`.
    pub async fn wait_and_complete(self) -> Result<StoredToken> {
        let (_tx, rx) = tokio::sync::oneshot::channel();
        self.wait_and_complete_with_manual(rx).await
    }
}

/// Prepare and bind a new OAuth 2.0 PKCE loopback login session so the loopback port is
/// ready before displaying the authorization URL (for both TUI modal and CLI `--login`).
///
/// Automatically merges `requested_scopes` with any scopes already present in `token_file`
/// so authenticating from one `dash-suite` app preserves scopes granted for sibling apps.
pub async fn start_login_session(
    app_name: &str,
    secret_path: &Path,
    token_file: &Path,
    oauth_port: u16,
    requested_scopes: &[String],
) -> Result<PendingLoginSession> {
    if let Some(parent) = token_file.parent() {
        ensure_secret_dir(parent)?;
    }
    let creds = ClientCredentials::load(secret_path)?;

    let listener = TcpListener::bind(("127.0.0.1", oauth_port))
        .await
        .with_context(|| {
            format!("failed to bind OAuth loopback listener on 127.0.0.1:{oauth_port}")
        })?;
    let port = listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(oauth_port);

    let redirect_uri = format!("http://127.0.0.1:{port}");
    let existing_scopes = StoredToken::load(token_file)
        .map(|t| t.granted_scopes())
        .unwrap_or_default();
    let scopes = merge_scopes(requested_scopes, &existing_scopes);

    let verifier = generate_code_verifier();
    let challenge = compute_code_challenge(&verifier);
    let expected_state = generate_state();
    let auth_url = build_auth_url(&creds, &redirect_uri, &scopes, &challenge, &expected_state)?;

    let host_hint = env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "<host>".to_string());
    let ssh_tunnel_cmd = format!("ssh -L {port}:127.0.0.1:{port} {host_hint}");

    Ok(PendingLoginSession {
        app_name: app_name.to_string(),
        creds,
        token_file: token_file.to_path_buf(),
        listener,
        port,
        redirect_uri,
        scopes,
        verifier,
        expected_state,
        auth_url,
        ssh_tunnel_cmd,
    })
}

/// Run the interactive/headless-SSH OAuth 2.0 login flow with PKCE and loopback HTTP listener.
pub async fn run_login_flow(
    app_name: &str,
    secret_path: &Path,
    token_file: &Path,
    oauth_port: u16,
    requested_scopes: &[String],
) -> Result<StoredToken> {
    let session = start_login_session(
        app_name,
        secret_path,
        token_file,
        oauth_port,
        requested_scopes,
    )
    .await?;
    let port = session.port();

    println!("Open the following URL in your browser to authorize {app_name}:\n");
    println!("  {}\n", session.auth_url());
    println!("If you are connected over SSH, forward the loopback port from your local machine:");
    println!("  {}\n", session.ssh_tunnel_cmd());
    println!("Waiting for OAuth callback on http://127.0.0.1:{port} ...");

    let token = session.wait_and_complete().await?;
    println!(
        "Authentication successful. Token saved to {} (mode 0600).",
        token_file.display()
    );
    Ok(token)
}

async fn wait_for_oauth_callback(
    listener: &TcpListener,
    expected_state: &str,
    app_name: &str,
) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            continue;
        }
        let request = String::from_utf8_lossy(&buf[..n]);
        let first_line = request.lines().next().unwrap_or_default();
        let target = first_line.split_whitespace().nth(1).unwrap_or("/");

        if target.starts_with("/favicon.ico") {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue;
        }

        let full_url = Url::parse(&format!("http://127.0.0.1{target}"))
            .context("invalid OAuth callback request target")?;
        let params: HashMap<String, String> = full_url.query_pairs().into_owned().collect();

        if let Some(err) = params.get("error") {
            let body = format!(
                "<html><body><h2>Authorization failed</h2><p>Error: {err}</p></body></html>"
            );
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            bail!("OAuth authorization denied: {err}");
        }

        let Some(code) = params.get("code").cloned() else {
            let body = "<html><body><p>Missing authorization code.</p></body></html>";
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            continue;
        };

        let received_state = params.get("state").map(String::as_str).unwrap_or("");
        if received_state != expected_state {
            let body = "<html><body><h2>Invalid OAuth state</h2></body></html>";
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            bail!("OAuth state mismatch");
        }

        let body = format!(
            "<html><body><h2>{app_name} authenticated</h2><p>You may close this browser tab and return to your terminal.</p></body></html>"
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        return Ok(code);
    }
}

async fn exchange_code_for_token(
    http: &reqwest::Client,
    creds: &ClientCredentials,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<StoredToken> {
    let mut form = vec![
        ("code", code),
        ("client_id", creds.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
        ("code_verifier", code_verifier),
    ];
    if !creds.client_secret.is_empty() {
        form.push(("client_secret", creds.client_secret.as_str()));
    }

    let resp = http
        .post(&creds.token_uri)
        .form(&form)
        .send()
        .await
        .context("failed to contact Google OAuth token endpoint")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("OAuth token exchange failed ({status}): {text}");
    }

    let payload: TokenEndpointResponse = resp
        .json()
        .await
        .context("failed to decode OAuth token response")?;

    Ok(StoredToken {
        access_token: payload.access_token,
        refresh_token: payload.refresh_token,
        token_type: payload.token_type,
        expires_at: Utc::now() + Duration::seconds(payload.expires_in),
        scope: payload.scope,
    })
}

/// Thread-safe OAuth access token manager with automatic refresh and shared-disk reload.
#[derive(Debug, Clone)]
pub struct TokenManager {
    inner: Arc<TokenManagerInner>,
}

#[derive(Debug)]
struct TokenManagerInner {
    creds: ClientCredentials,
    token_path: PathBuf,
    token: RwLock<StoredToken>,
    http: reqwest::Client,
}

impl TokenManager {
    pub fn load(secret_path: &Path, token_path: &Path) -> Result<Self> {
        let creds = ClientCredentials::load(secret_path)?;
        let token = StoredToken::load(token_path)?;
        Ok(Self {
            inner: Arc::new(TokenManagerInner {
                creds,
                token_path: token_path.to_path_buf(),
                token: RwLock::new(token),
                http: reqwest::Client::new(),
            }),
        })
    }

    /// Return a valid access token, picking up fresher tokens written to disk by sibling
    /// `dash-suite` processes before issuing a network refresh.
    pub async fn access_token(&self) -> Result<String> {
        {
            let guard = self.inner.token.read().await;
            if !guard.is_expired() {
                return Ok(guard.access_token.clone());
            }
        }
        // Check whether a sibling app (e.g. gmail-dash / drive-dash) already refreshed token.json.
        if let Ok(on_disk) = StoredToken::load(&self.inner.token_path) {
            if !on_disk.is_expired() {
                let mut guard = self.inner.token.write().await;
                let access = on_disk.access_token.clone();
                *guard = on_disk;
                return Ok(access);
            }
        }
        self.force_refresh().await
    }

    /// Force an access token refresh using the stored refresh token.
    pub async fn force_refresh(&self) -> Result<String> {
        let mut guard = self.inner.token.write().await;
        let refresh_token = guard
            .refresh_token
            .clone()
            .ok_or_else(|| anyhow!("no refresh token stored — run `--login` again"))?;

        let mut form = vec![
            ("client_id", self.inner.creds.client_id.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ];
        if !self.inner.creds.client_secret.is_empty() {
            form.push(("client_secret", self.inner.creds.client_secret.as_str()));
        }

        let resp = self
            .inner
            .http
            .post(&self.inner.creds.token_uri)
            .form(&form)
            .send()
            .await
            .context("failed to refresh OAuth access token")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("OAuth token refresh failed ({status}): {body}");
        }

        let payload: TokenEndpointResponse = resp
            .json()
            .await
            .context("failed to decode refreshed OAuth token response")?;

        guard.access_token = payload.access_token.clone();
        guard.token_type = payload.token_type;
        guard.expires_at = Utc::now() + Duration::seconds(payload.expires_in);
        if payload.refresh_token.is_some() {
            guard.refresh_token = payload.refresh_token;
        }
        if payload.scope.is_some() {
            guard.scope = payload.scope;
        }

        let _ = guard.save(&self.inner.token_path);
        Ok(payload.access_token)
    }

    /// Check whether a specific OAuth scope was granted in the stored token.
    pub async fn has_scope(&self, scope: &str) -> bool {
        let guard = self.inner.token.read().await;
        guard.has_scope(scope)
    }

    pub async fn granted_scopes(&self) -> Vec<String> {
        let guard = self.inner.token.read().await;
        guard.granted_scopes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(compute_code_challenge(verifier), expected);
    }

    #[test]
    fn auth_url_contains_pkce_incremental_scopes_and_scopes() {
        let creds = ClientCredentials {
            client_id: "example-client-id".to_string(),
            client_secret: "example-secret".to_string(),
            auth_uri: DEFAULT_AUTH_URI.to_string(),
            token_uri: DEFAULT_TOKEN_URI.to_string(),
        };
        let scopes = vec![SCOPE_GMAIL_MODIFY.to_string(), SCOPE_DRIVE.to_string()];
        let url = build_auth_url(
            &creds,
            "http://127.0.0.1:8765",
            &scopes,
            "challenge123",
            "state456",
        )
        .expect("valid auth url");

        assert!(url.contains("code_challenge=challenge123"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state456"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("include_granted_scopes=true"));
        assert!(url.contains("gmail.modify"));
        assert!(url.contains("drive"));
    }

    #[test]
    fn merge_scopes_preserves_order_and_deduplicates() {
        let req = vec![SCOPE_DRIVE.to_string()];
        let existing = vec![
            SCOPE_GMAIL_MODIFY.to_string(),
            SCOPE_DRIVE.to_string(),
            SCOPE_CALENDAR_EVENTS.to_string(),
        ];
        assert_eq!(
            merge_scopes(&req, &existing),
            vec![
                SCOPE_DRIVE.to_string(),
                SCOPE_GMAIL_MODIFY.to_string(),
                SCOPE_CALENDAR_EVENTS.to_string()
            ]
        );
    }

    #[test]
    fn migrate_moves_legacy_gmail_dash_credentials_and_sets_perms() {
        let base = std::env::temp_dir().join(format!("dash-auth-migrate-{}", generate_state()));
        let legacy_dir = base.join("gmail-dash");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("client_secret.json"),
            r#"{"installed":{"client_id":"cid","client_secret":"sec"}}"#,
        )
        .unwrap();
        fs::write(
            legacy_dir.join("token.json"),
            r#"{"access_token":"tok","refresh_token":"ref","token_type":"Bearer","expires_at":"2099-01-01T00:00:00Z","scope":"https://www.googleapis.com/auth/drive"}"#,
        )
        .unwrap();

        let paths = GoogleAuthPaths::from_xdg_config(base.clone(), None);
        assert_eq!(paths.dir, base.join("dash-suite").join("google"));
        assert_eq!(paths.migrate_from_legacy_gmail().unwrap(), 2);

        // Legacy files moved away; unified files exist with 0600 perms
        assert!(!legacy_dir.join("client_secret.json").exists());
        assert!(!legacy_dir.join("token.json").exists());
        assert!(paths.client_secret_file.exists());
        assert!(paths.token_file.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&paths.token_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(&paths.dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // Second migration call is a no-op
        assert_eq!(paths.migrate_from_legacy_gmail().unwrap(), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn account_isolation_separates_unified_google_dirs() {
        let base = PathBuf::from("/tmp/xdg-cfg");
        let default_paths = GoogleAuthPaths::from_xdg_config(base.clone(), None);
        let work_paths = GoogleAuthPaths::from_xdg_config(base, Some("work"));

        assert_eq!(
            default_paths.dir,
            PathBuf::from("/tmp/xdg-cfg/dash-suite/google")
        );
        assert_eq!(
            work_paths.dir,
            PathBuf::from("/tmp/xdg-cfg/dash-suite/google/accounts/work")
        );
        assert_eq!(
            work_paths.legacy_gmail_dir,
            PathBuf::from("/tmp/xdg-cfg/gmail-dash/accounts/work")
        );
    }

    #[tokio::test]
    async fn token_manager_picks_up_refreshed_token_from_disk() {
        let base = std::env::temp_dir().join(format!("dash-auth-tm-{}", generate_state()));
        let paths = GoogleAuthPaths::from_xdg_config(base.clone(), None);
        save_client_credentials_from_pair(&paths, "cid", "sec").unwrap();

        let expired = StoredToken {
            access_token: "old-token".to_string(),
            refresh_token: Some("ref".to_string()),
            token_type: "Bearer".to_string(),
            expires_at: Utc::now() - Duration::minutes(10),
            scope: Some(SCOPE_DRIVE.to_string()),
        };
        expired.save(&paths.token_file).unwrap();

        let tm = TokenManager::load(&paths.client_secret_file, &paths.token_file).unwrap();

        // Simulate sibling app writing a fresh token to shared token.json
        let fresh = StoredToken {
            access_token: "fresh-sibling-token".to_string(),
            refresh_token: Some("ref".to_string()),
            token_type: "Bearer".to_string(),
            expires_at: Utc::now() + Duration::hours(1),
            scope: Some(SCOPE_DRIVE.to_string()),
        };
        fresh.save(&paths.token_file).unwrap();

        assert_eq!(tm.access_token().await.unwrap(), "fresh-sibling-token");
        let _ = fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn start_login_session_merges_existing_scopes_and_releases_port() {
        let base = std::env::temp_dir().join(format!("dash-auth-sess-{}", generate_state()));
        let paths = GoogleAuthPaths::from_xdg_config(base.clone(), None);
        save_client_credentials_from_pair(&paths, "test-client-id", "test-secret").unwrap();

        let prev = StoredToken {
            access_token: "tok".to_string(),
            refresh_token: Some("ref".to_string()),
            token_type: "Bearer".to_string(),
            expires_at: Utc::now() + Duration::hours(1),
            scope: Some(SCOPE_GMAIL_MODIFY.to_string()),
        };
        prev.save(&paths.token_file).unwrap();

        let session = start_login_session(
            "drive-dash",
            &paths.client_secret_file,
            &paths.token_file,
            0,
            &[SCOPE_DRIVE.to_string()],
        )
        .await
        .expect("start_login_session");
        let port = session.port();
        assert!(port > 0);
        assert!(session.scopes().contains(&SCOPE_DRIVE.to_string()));
        assert!(session.scopes().contains(&SCOPE_GMAIL_MODIFY.to_string()));
        assert!(session.auth_url().contains("include_granted_scopes=true"));

        drop(session);
        let rebound = TcpListener::bind(("127.0.0.1", port)).await;
        assert!(rebound.is_ok(), "port should be released on drop");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_redirect_input_handles_urls_and_raw_codes() {
        assert_eq!(
            parse_redirect_input("http://127.0.0.1:8765/?state=abc&code=4/xyz", "abc").unwrap(),
            "4/xyz"
        );
        assert_eq!(
            parse_redirect_input("4/rawcode", "abc").unwrap(),
            "4/rawcode"
        );
        assert!(
            parse_redirect_input("http://127.0.0.1:8765/?state=wrong&code=4/xyz", "abc").is_err()
        );
        assert!(parse_redirect_input("http://127.0.0.1:8765/?error=access_denied", "abc").is_err());
    }

    #[tokio::test]
    async fn calendar_scope_satisfies_calendar_events_superset() {
        assert!(scope_satisfies(SCOPE_CALENDAR, SCOPE_CALENDAR));
        assert!(scope_satisfies(SCOPE_CALENDAR, SCOPE_CALENDAR_EVENTS));
        assert!(scope_satisfies(
            SCOPE_CALENDAR_EVENTS,
            SCOPE_CALENDAR_EVENTS
        ));
        assert!(!scope_satisfies(SCOPE_CALENDAR_EVENTS, SCOPE_CALENDAR));

        let full_token = StoredToken {
            access_token: "tok".to_string(),
            refresh_token: Some("ref".to_string()),
            token_type: "Bearer".to_string(),
            expires_at: Utc::now() + Duration::hours(1),
            scope: Some(format!("{SCOPE_GMAIL_MODIFY} {SCOPE_CALENDAR}")),
        };
        assert!(full_token.has_scope(SCOPE_CALENDAR));
        assert!(full_token.has_scope(SCOPE_CALENDAR_EVENTS));
        assert!(full_token.has_all_scopes(&[
            SCOPE_GMAIL_MODIFY.to_string(),
            SCOPE_CALENDAR_EVENTS.to_string(),
        ]));

        let events_only = StoredToken {
            scope: Some(SCOPE_CALENDAR_EVENTS.to_string()),
            ..full_token.clone()
        };
        assert!(events_only.has_scope(SCOPE_CALENDAR_EVENTS));
        assert!(!events_only.has_scope(SCOPE_CALENDAR));

        let base = std::env::temp_dir().join(format!("dash-auth-cal-scope-{}", generate_state()));
        let paths = GoogleAuthPaths::from_xdg_config(base.clone(), None);
        save_client_credentials_from_pair(&paths, "cid", "sec").unwrap();
        full_token.save(&paths.token_file).unwrap();

        let tm = TokenManager::load(&paths.client_secret_file, &paths.token_file).unwrap();
        assert!(tm.has_scope(SCOPE_CALENDAR).await);
        assert!(tm.has_scope(SCOPE_CALENDAR_EVENTS).await);
        assert!(!tm.has_scope(SCOPE_DRIVE).await);
        let _ = fs::remove_dir_all(&base);
    }
}
