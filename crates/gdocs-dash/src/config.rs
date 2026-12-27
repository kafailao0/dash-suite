//! XDG paths and TOML configuration for `gdocs-dash`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use dash_auth::{
    expand_tilde, sanitize_account_name, GoogleAuthPaths, DEFAULT_OAUTH_PORT, SCOPE_DOCUMENTS,
    SCOPE_DRIVE, SCOPE_SPREADSHEETS,
};
use serde::{Deserialize, Serialize};

const APP_NAME: &str = "gdocs-dash";

/// Resolved XDG Base Directory paths for `gdocs-dash`, sharing Google OAuth credentials
/// with `gmail-dash` and `drive-dash` via `$XDG_CONFIG_HOME/dash-suite/google/`.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub account: Option<String>,
    pub auth: GoogleAuthPaths,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_file: PathBuf,
    pub token_file: PathBuf,
    pub state_file: PathBuf,
    pub metadata_cache_file: PathBuf,
    pub docs_cache_dir: PathBuf,
    pub sheets_cache_dir: PathBuf,
    pub image_cache_dir: PathBuf,
}

impl AppPaths {
    /// Resolve XDG paths and migrate any legacy `gmail-dash` credentials automatically.
    pub fn resolve(account: Option<&str>) -> Result<Self> {
        let home = dirs::home_dir().context("could not determine home directory")?;

        let xdg_config = env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_data = env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        let xdg_cache = env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"));

        let paths = Self::from_roots(xdg_config, xdg_data, xdg_cache, account);
        let _ = paths.auth.migrate_from_legacy_gmail();
        Ok(paths)
    }

    /// Construct `AppPaths` from explicit XDG roots (useful for tests & demo mode).
    pub fn from_roots(
        xdg_config: PathBuf,
        xdg_data: PathBuf,
        xdg_cache: PathBuf,
        account: Option<&str>,
    ) -> Self {
        let auth = GoogleAuthPaths::from_xdg_config(xdg_config.clone(), account);
        let clean_account = account
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
            .map(sanitize_account_name);

        let (config_dir, data_dir, cache_dir) = match &clean_account {
            Some(acct) => (
                xdg_config.join(APP_NAME).join("accounts").join(acct),
                xdg_data.join(APP_NAME).join("accounts").join(acct),
                xdg_cache.join(APP_NAME).join("accounts").join(acct),
            ),
            None => (
                xdg_config.join(APP_NAME),
                xdg_data.join(APP_NAME),
                xdg_cache.join(APP_NAME),
            ),
        };

        let config_file = config_dir.join("config.toml");
        let token_file = auth.token_file.clone();
        let state_file = data_dir.join("state.json");
        let metadata_cache_file = cache_dir.join("metadata.json");
        let docs_cache_dir = cache_dir.join("docs");
        let sheets_cache_dir = cache_dir.join("sheets");
        let image_cache_dir = cache_dir.join("images");

        Self {
            account: clean_account,
            auth,
            config_dir,
            data_dir,
            cache_dir,
            config_file,
            token_file,
            state_file,
            metadata_cache_file,
            docs_cache_dir,
            sheets_cache_dir,
            image_cache_dir,
        }
    }

    /// Ensure all required directories exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        self.auth.ensure_dir()?;
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.docs_cache_dir,
            &self.sheets_cache_dir,
            &self.image_cache_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

/// Application configuration loaded from `$XDG_CONFIG_HOME/gdocs-dash/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_oauth_port")]
    pub oauth_port: u16,

    #[serde(default)]
    pub client_secret_path: Option<PathBuf>,

    /// Background refresh / Drive changes polling interval in seconds (0 disables).
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,

    /// Maximum disk cache size in MiB for inline images.
    #[serde(default = "default_cache_max_mb")]
    pub cache_max_mb: u64,

    /// Debounce idle auto-save delay in milliseconds for Docs editing.
    #[serde(default = "default_doc_autosave_ms")]
    pub doc_autosave_ms: u64,

    /// Debounce idle auto-save delay in milliseconds for Sheets editing.
    #[serde(default = "default_sheet_autosave_ms")]
    pub sheet_autosave_ms: u64,

    /// Maximum number of top/visible files whose open comments are hydrated on dashboard refresh.
    #[serde(default = "default_comment_hydration_limit")]
    pub comment_hydration_limit: usize,

    /// Whether to display inline Docs suggestions by default.
    #[serde(default = "default_true")]
    pub show_inline_suggestions: bool,

    /// Whether to enable cell text wrapping in Sheets by default.
    #[serde(default = "default_true")]
    pub sheet_wrap_cells: bool,
}

fn default_oauth_port() -> u16 {
    DEFAULT_OAUTH_PORT
}

fn default_poll_interval() -> u64 {
    60
}

fn default_cache_max_mb() -> u64 {
    128
}

fn default_doc_autosave_ms() -> u64 {
    1500
}

fn default_sheet_autosave_ms() -> u64 {
    1000
}

fn default_comment_hydration_limit() -> usize {
    18
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            oauth_port: default_oauth_port(),
            client_secret_path: None,
            poll_interval_secs: default_poll_interval(),
            cache_max_mb: default_cache_max_mb(),
            doc_autosave_ms: default_doc_autosave_ms(),
            sheet_autosave_ms: default_sheet_autosave_ms(),
            comment_hydration_limit: default_comment_hydration_limit(),
            show_inline_suggestions: true,
            sheet_wrap_cells: true,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("failed to parse config {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(self).context("failed to serialize config")?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, serialized)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn resolved_client_secret_path(&self, paths: &AppPaths) -> PathBuf {
        match &self.client_secret_path {
            Some(p) => expand_tilde(p),
            None => paths.auth.client_secret_file.clone(),
        }
    }

    /// Official public Google Workspace OAuth scopes requested by `gdocs-dash`.
    pub fn required_scopes(&self) -> Vec<String> {
        vec![
            SCOPE_DRIVE.to_string(),
            SCOPE_DOCUMENTS.to_string(),
            SCOPE_SPREADSHEETS.to_string(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_paths_use_unified_google_auth_store() {
        let paths = AppPaths::from_roots(
            PathBuf::from("/tmp/cfg"),
            PathBuf::from("/tmp/data"),
            PathBuf::from("/tmp/cache"),
            Some("work"),
        );
        assert_eq!(
            paths.token_file,
            PathBuf::from("/tmp/cfg/dash-suite/google/accounts/work/token.json")
        );
        assert_eq!(
            paths.config_file,
            PathBuf::from("/tmp/cfg/gdocs-dash/accounts/work/config.toml")
        );
        assert_eq!(
            paths.state_file,
            PathBuf::from("/tmp/data/gdocs-dash/accounts/work/state.json")
        );
    }

    #[test]
    fn required_scopes_include_drive_docs_sheets() {
        let cfg = Config::default();
        let scopes = cfg.required_scopes();
        assert!(scopes.iter().any(|s| s == SCOPE_DRIVE));
        assert!(scopes.iter().any(|s| s == SCOPE_DOCUMENTS));
        assert!(scopes.iter().any(|s| s == SCOPE_SPREADSHEETS));
    }
}
