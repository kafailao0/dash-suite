//! `gmail-dash` Google OAuth 2.0 adapter backed by the shared `dash-auth` crate.

use std::path::PathBuf;

use anyhow::Result;

pub use dash_auth::{
    build_auth_url, compute_code_challenge, generate_code_verifier, generate_state,
    parse_client_credentials_json, parse_redirect_input, ClientCredentials, GoogleAuthPaths,
    PendingLoginSession, StoredToken, TokenManager, SCOPE_CALENDAR_EVENTS,
    SCOPE_CONTACTS_OTHER_READONLY, SCOPE_CONTACTS_READONLY, SCOPE_DRIVE, SCOPE_GMAIL_MODIFY,
    SCOPE_GMAIL_SETTINGS_BASIC,
};

use crate::config::{AppPaths, Config};

/// Validate raw Google OAuth client JSON and save it to the unified
/// `$XDG_CONFIG_HOME/dash-suite/google/client_secret.json` with `0600` permissions.
pub fn save_client_credentials_from_json(
    paths: &AppPaths,
    raw_json: &str,
) -> Result<(PathBuf, ClientCredentials)> {
    dash_auth::save_client_credentials_from_json(&paths.auth, raw_json)
}

/// Validate a `client_id` + `client_secret` pair and save it to the unified
/// `$XDG_CONFIG_HOME/dash-suite/google/client_secret.json` with `0600` permissions.
pub fn save_client_credentials_from_pair(
    paths: &AppPaths,
    client_id: &str,
    client_secret: &str,
) -> Result<PathBuf> {
    dash_auth::save_client_credentials_from_pair(&paths.auth, client_id, client_secret)
}

/// Load a [`TokenManager`] using `gmail-dash` config and unified `dash-auth` paths.
pub fn load_token_manager(config: &Config, paths: &AppPaths) -> Result<TokenManager> {
    let secret_path = config.resolved_client_secret_path(paths);
    TokenManager::load(&secret_path, &paths.token_file)
}

/// Prepare and bind a new OAuth 2.0 PKCE loopback login session for `gmail-dash`.
pub async fn start_login_session(config: &Config, paths: &AppPaths) -> Result<PendingLoginSession> {
    paths.ensure_dirs()?;
    let secret_path = config.resolved_client_secret_path(paths);
    let scopes = config.required_scopes();
    dash_auth::start_login_session(
        "gmail-dash",
        &secret_path,
        &paths.token_file,
        config.oauth_port,
        &scopes,
    )
    .await
}

/// Run the interactive/headless-SSH OAuth 2.0 login flow for `gmail-dash`.
pub async fn run_login_flow(config: &Config, paths: &AppPaths) -> Result<StoredToken> {
    paths.ensure_dirs()?;
    let secret_path = config.resolved_client_secret_path(paths);
    let scopes = config.required_scopes();
    dash_auth::run_login_flow(
        "gmail-dash",
        &secret_path,
        &paths.token_file,
        config.oauth_port,
        &scopes,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokio::net::TcpListener;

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
        let secret_path = paths.auth.client_secret_file.clone();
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

        drop(session);
        let rebound = TcpListener::bind(("127.0.0.1", port)).await;
        assert!(rebound.is_ok(), "port should be released on drop");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn save_client_credentials_from_pair_writes_to_unified_google_dir() {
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
        assert_eq!(dest, paths.auth.client_secret_file);
        assert!(dest.ends_with("dash-suite/google/client_secret.json"));

        let loaded = ClientCredentials::load(&dest).expect("reload saved credentials");
        assert_eq!(loaded.client_id, "my-client-id.apps.googleusercontent.com");
        assert_eq!(loaded.client_secret, "my-client-secret");

        let _ = fs::remove_dir_all(&base);
    }
}
