use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use url::Url;

use crate::config::{AppPaths, Config};

pub const SCOPE_GMAIL_MODIFY: &str = "https://www.googleapis.com/auth/gmail.modify";
pub const SCOPE_GMAIL_SETTINGS_BASIC: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
pub const SCOPE_CALENDAR_EVENTS: &str = "https://www.googleapis.com/auth/calendar.events";
pub const SCOPE_DRIVE: &str = "https://www.googleapis.com/auth/drive";
pub const SCOPE_CONTACTS_READONLY: &str = "https://www.googleapis.com/auth/contacts.readonly";
pub const SCOPE_CONTACTS_OTHER_READONLY: &str =
    "https://www.googleapis.com/auth/contacts.other.readonly";

const DEFAULT_AUTH_URI: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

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

/// Validate raw Google OAuth client JSON and save it to `$XDG_CONFIG_HOME/gmail-dash/client_secret.json`
/// with `0600` file permissions and `0700` parent directory permissions on Unix.
pub fn save_client_credentials_from_json(
    paths: &AppPaths,
    raw_json: &str,
) -> Result<(PathBuf, ClientCredentials)> {
    let creds = parse_client_credentials_json(raw_json)?;
    ensure_secret_dir(&paths.config_dir)?;
    let dest = paths.config_dir.join("client_secret.json");
    write_secret_file(&dest, raw_json.trim().as_bytes())?;
    Ok((dest, creds))
}

/// Validate a `client_id` + `client_secret` pair, format as a standard Google Desktop OAuth JSON,
/// and save to `$XDG_CONFIG_HOME/gmail-dash/client_secret.json` with `0600` perms (`0700` parent dir).
pub fn save_client_credentials_from_pair(
    paths: &AppPaths,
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
    ensure_secret_dir(&paths.config_dir)?;
    let dest = paths.config_dir.join("client_secret.json");
    write_secret_file(&dest, json.as_bytes())?;
    Ok(dest)
}

fn ensure_secret_dir(dir: &Path) -> Result<()> {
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

/// OAuth tokens persisted to `$XDG_CONFIG_HOME/gmail-dash/token.json` with `0600` permissions.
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
            .map(|s| s.split_whitespace().any(|part| part == scope))
            .unwrap_or(false)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read OAuth token file {} — run `gmail-dash --login` first",
                path.display()
            )
        })?;
        serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse OAuth token JSON {}", path.display()))
    }

    /// Save token JSON with strict `0600` permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).context("failed to serialize OAuth token")?;
        write_secret_file(path, json.as_bytes())
    }
}

fn write_secret_file(path: &Path, content: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, content)
        .with_context(|| format!("failed to write temporary token file {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set 0600 permissions on {}", tmp.display()))?;
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to move token file into place at {}", path.display()))?;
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

/// Build the Google OAuth 2.0 authorization URL with PKCE (`S256`).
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
        let manual_fut = async move {
            match manual_rx.await {
                Ok(raw_input) => parse_redirect_input(&raw_input, expected_state),
                Err(_) => std::future::pending().await,
            }
        };

        let code = tokio::select! {
            cb = wait_for_oauth_callback(&self.listener, expected_state) => cb?,
            manual = manual_fut => manual?,
        };

        let http = reqwest::Client::new();
        let token = exchange_code_for_token(
            &http,
            &self.creds,
            &code,
            &self.verifier,
            &self.redirect_uri,
        )
        .await?;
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
pub async fn start_login_session(config: &Config, paths: &AppPaths) -> Result<PendingLoginSession> {
    paths.ensure_dirs()?;
    let secret_path = config.resolved_client_secret_path(paths);
    let creds = ClientCredentials::load(&secret_path)?;

    let requested_port = config.oauth_port;
    let listener = TcpListener::bind(("127.0.0.1", requested_port))
        .await
        .with_context(|| {
            format!("failed to bind OAuth loopback listener on 127.0.0.1:{requested_port}")
        })?;
    let port = listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(requested_port);

    let redirect_uri = format!("http://127.0.0.1:{port}");
    let scopes = config.required_scopes();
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
        creds,
        token_file: paths.token_file.clone(),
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
pub async fn run_login_flow(config: &Config, paths: &AppPaths) -> Result<StoredToken> {
    let session = start_login_session(config, paths).await?;
    let port = session.port();

    println!("Open the following URL in your browser to authorize gmail-dash:\n");
    println!("  {}\n", session.auth_url());
    println!("If you are connected over SSH, forward the loopback port from your local machine:");
    println!("  {}\n", session.ssh_tunnel_cmd());
    println!("Waiting for OAuth callback on http://127.0.0.1:{port} ...");

    let token = session.wait_and_complete().await?;
    println!(
        "Authentication successful. Token saved to {} (mode 0600).",
        paths.token_file.display()
    );
    Ok(token)
}

async fn wait_for_oauth_callback(listener: &TcpListener, expected_state: &str) -> Result<String> {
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

        let body = "<html><body><h2>gmail-dash authenticated</h2><p>You may close this browser tab and return to your terminal.</p></body></html>";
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

/// Thread-safe OAuth access token manager with automatic in-memory refresh.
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
    pub fn load(config: &Config, paths: &AppPaths) -> Result<Self> {
        let secret_path = config.resolved_client_secret_path(paths);
        let creds = ClientCredentials::load(&secret_path)?;
        let token = StoredToken::load(&paths.token_file)?;
        Ok(Self {
            inner: Arc::new(TokenManagerInner {
                creds,
                token_path: paths.token_file.clone(),
                token: RwLock::new(token),
                http: reqwest::Client::new(),
            }),
        })
    }

    /// Return a valid access token, refreshing automatically when expired.
    pub async fn access_token(&self) -> Result<String> {
        {
            let guard = self.inner.token.read().await;
            if !guard.is_expired() {
                return Ok(guard.access_token.clone());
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
            .ok_or_else(|| anyhow!("no refresh token stored — run `gmail-dash --login` again"))?;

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
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(compute_code_challenge(verifier), expected);
    }

    #[test]
    fn auth_url_contains_pkce_and_scopes() {
        let creds = ClientCredentials {
            client_id: "example-client-id".to_string(),
            client_secret: "example-secret".to_string(),
            auth_uri: DEFAULT_AUTH_URI.to_string(),
            token_uri: DEFAULT_TOKEN_URI.to_string(),
        };
        let scopes = vec![
            SCOPE_GMAIL_MODIFY.to_string(),
            SCOPE_CALENDAR_EVENTS.to_string(),
        ];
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
        assert!(url.contains("gmail.modify"));
        assert!(url.contains("calendar.events"));
    }

    #[tokio::test]
    async fn start_login_session_binds_and_releases_on_drop() {
        let base = std::env::temp_dir().join(format!("gmail-dash-auth-test-{}", generate_state()));
        let paths = AppPaths::from_roots(
            base.join("config"),
            base.join("data"),
            base.join("cache"),
            None,
        );
        paths.ensure_dirs().expect("dirs");
        let secret_path = paths.config_dir.join("client_secret.json");
        fs::write(
            &secret_path,
            r#"{"installed":{"client_id":"test-client-id","client_secret":"test-secret"}}"#,
        )
        .expect("write secret");

        let cfg = Config {
            client_secret_path: Some(secret_path),
            oauth_port: 0,
            enable_calendar: true,
            ..Config::default()
        };

        let session = start_login_session(&cfg, &paths)
            .await
            .expect("start_login_session");
        let port = session.port();
        assert!(port > 0);
        assert!(session.auth_url().contains("code_challenge_method=S256"));
        assert!(session.auth_url().contains(&format!("127.0.0.1%3A{port}")));
        assert!(session
            .ssh_tunnel_cmd()
            .starts_with(&format!("ssh -L {port}:127.0.0.1:{port} ")));
        assert!(session
            .scopes()
            .contains(&SCOPE_CALENDAR_EVENTS.to_string()));

        // Dropping the session releases the bound loopback port.
        drop(session);
        let rebound = TcpListener::bind(("127.0.0.1", port)).await;
        assert!(rebound.is_ok(), "port should be released on drop");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_client_credentials_json_accepts_installed_and_web() {
        let installed = r#"{"installed":{"client_id":"id-1","client_secret":"sec-1"}}"#;
        let creds = parse_client_credentials_json(installed).expect("installed creds");
        assert_eq!(creds.client_id, "id-1");
        assert_eq!(creds.client_secret, "sec-1");
        assert_eq!(creds.auth_uri, DEFAULT_AUTH_URI);

        let web = r#"{"web":{"client_id":"id-2","client_secret":"sec-2"}}"#;
        let creds2 = parse_client_credentials_json(web).expect("web creds");
        assert_eq!(creds2.client_id, "id-2");

        assert!(parse_client_credentials_json(r#"{"other":{}}"#).is_err());
        assert!(parse_client_credentials_json(r#"{"installed":{"client_id":""}}"#).is_err());
    }

    #[test]
    fn save_client_credentials_from_pair_writes_valid_json_with_0600_perms() {
        let base = std::env::temp_dir().join(format!("gmail-dash-cred-test-{}", generate_state()));
        let paths = AppPaths::from_roots(
            base.join("config"),
            base.join("data"),
            base.join("cache"),
            None,
        );

        let dest = save_client_credentials_from_pair(
            &paths,
            "  my-client-id.apps.googleusercontent.com  ",
            "  my-client-secret  ",
        )
        .expect("save pair");
        assert_eq!(dest, paths.config_dir.join("client_secret.json"));

        let loaded = ClientCredentials::load(&dest).expect("reload saved credentials");
        assert_eq!(loaded.client_id, "my-client-id.apps.googleusercontent.com");
        assert_eq!(loaded.client_secret, "my-client-secret");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            let dir_mode = fs::metadata(&paths.config_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }

        assert!(save_client_credentials_from_pair(&paths, "", "secret").is_err());
        assert!(save_client_credentials_from_pair(&paths, "id", "   ").is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_redirect_input_handles_urls_errors_state_and_raw_codes() {
        let url = "http://127.0.0.1:8765/?state=abc123&code=4/0A-sample-code&scope=gmail";
        assert_eq!(
            parse_redirect_input(url, "abc123").expect("full url"),
            "4/0A-sample-code"
        );

        // State mismatch should fail
        let err = parse_redirect_input(url, "different-state").unwrap_err();
        assert!(err.to_string().contains("state mismatch"));

        // Google error param should be surfaced
        let err_url = "http://127.0.0.1:8765/?error=access_denied&state=abc123";
        let err2 = parse_redirect_input(err_url, "abc123").unwrap_err();
        assert!(err2.to_string().contains("access_denied"));

        // Raw authorization code
        assert_eq!(
            parse_redirect_input("  4/0A-raw-code  ", "abc123").expect("raw code"),
            "4/0A-raw-code"
        );

        // Empty input fails
        assert!(parse_redirect_input("   ", "abc123").is_err());
    }
}
