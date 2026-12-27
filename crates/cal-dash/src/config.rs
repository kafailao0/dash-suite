//! XDG paths, TOML configuration, and Nerd Font icons for `cal-dash`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use dash_auth::{
    sanitize_account_name, GoogleAuthPaths, DEFAULT_OAUTH_PORT, SCOPE_CALENDAR,
    SCOPE_CONTACTS_OTHER_READONLY, SCOPE_CONTACTS_READONLY,
};
use serde::{Deserialize, Serialize};

use crate::models::CalendarView;

const APP_NAME: &str = "cal-dash";

/// Standard Nerd Font & Unicode icons used across `cal-dash`.
pub mod icons {
    pub const CALENDAR: &str = "\u{f00ed}";
    pub const RECURRING: &str = "\u{f0456}";
    pub const MEET: &str = "\u{f036b}";
    pub const BELL: &str = "\u{f009a}";
    pub const CHECK: &str = "\u{f00c}";
    pub const CROSS: &str = "\u{f00d}";
    pub const QUESTION: &str = "?";
    pub const NEEDS_ACTION: &str = "!";
    pub const NOTES: &str = "\u{f0219}";
    pub const LINK: &str = "\u{f0c1}";
    pub const SEARCH: &str = "\u{f002}";
    pub const BOLT: &str = "⚡";
    pub const HOME: &str = "🏠";
    pub const OFFICE: &str = "🏢";
    pub const FOCUS: &str = "🎯";
    pub const OOO: &str = "🏖";
    pub const PIN: &str = "📍";
    pub const USERS: &str = "👥";
    pub const CLOCK: &str = "🕒";
    pub const WARN: &str = "⚠";
    pub const PILL_LEFT: &str = "\u{e0b6}";
    pub const PILL_RIGHT: &str = "\u{e0b4}";

    pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

    pub fn spinner_frame(tick: usize) -> &'static str {
        SPINNER_FRAMES[tick % SPINNER_FRAMES.len()]
    }
}

/// Resolved XDG Base Directory paths for `cal-dash`, sharing Google OAuth credentials
/// with sibling `dash-suite` apps via `$XDG_CONFIG_HOME/dash-suite/google/`.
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
    pub cache_file: PathBuf,
}

impl AppPaths {
    /// Resolve XDG paths and migrate any legacy `gmail-dash` Google credentials automatically.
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

    /// Construct `AppPaths` from explicit XDG roots (useful for tests).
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
        let cache_file = cache_dir.join("cache.json");

        Self {
            account: clean_account,
            auth,
            config_dir,
            data_dir,
            cache_dir,
            config_file,
            token_file,
            state_file,
            cache_file,
        }
    }

    /// Ensure all required directories exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        self.auth.ensure_dir()?;
        for dir in [&self.config_dir, &self.data_dir, &self.cache_dir] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

/// Natural-language quick-command backend settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NlCommandConfig {
    #[serde(default = "default_nl_binary")]
    pub binary: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_nl_effort")]
    pub effort: Option<String>,
    #[serde(default = "default_nl_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_nl_binary() -> String {
    "agy".to_string()
}

fn default_nl_effort() -> Option<String> {
    Some("low".to_string())
}

fn default_nl_timeout_secs() -> u64 {
    45
}

impl Default for NlCommandConfig {
    fn default() -> Self {
        Self {
            binary: default_nl_binary(),
            model: None,
            effort: default_nl_effort(),
            timeout_secs: default_nl_timeout_secs(),
        }
    }
}

/// User configuration loaded from `$XDG_CONFIG_HOME/cal-dash/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub client_secret_path: Option<PathBuf>,
    #[serde(default = "default_oauth_port")]
    pub oauth_port: u16,
    #[serde(default = "default_true")]
    pub enable_contacts: bool,
    #[serde(default)]
    pub open_command: Option<String>,
    #[serde(default)]
    pub editor: Option<String>,
    #[serde(default)]
    pub default_view: Option<String>,
    #[serde(default)]
    pub seven_day_mode: Option<bool>,
    #[serde(default = "default_some_true")]
    pub show_declined: Option<bool>,
    #[serde(default)]
    pub preferred_location: Option<String>,
    #[serde(default)]
    pub nl_command: NlCommandConfig,
}

fn default_true() -> bool {
    true
}

fn default_some_true() -> Option<bool> {
    Some(true)
}

fn default_oauth_port() -> u16 {
    DEFAULT_OAUTH_PORT
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_secret_path: None,
            oauth_port: default_oauth_port(),
            enable_contacts: true,
            open_command: None,
            editor: None,
            default_view: None,
            seven_day_mode: None,
            show_declined: Some(true),
            preferred_location: None,
            nl_command: NlCommandConfig::default(),
        }
    }
}

impl Config {
    /// Load configuration from `path`, returning `Config::default()` if absent.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML config {}", path.display()))?;
        Ok(cfg)
    }

    /// Persist configuration to `path` as TOML.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(self).context("failed to serialize config")?;
        fs::write(path, serialized)
            .with_context(|| format!("failed to write config file {}", path.display()))?;
        Ok(())
    }

    /// Resolve `client_secret_path`, defaulting to unified `$XDG_CONFIG_HOME/dash-suite/google/client_secret.json`.
    pub fn resolved_client_secret_path(&self, paths: &AppPaths) -> PathBuf {
        paths
            .auth
            .resolved_client_secret_path(self.client_secret_path.as_deref())
    }

    /// Parse configured `default_view`, if set and valid.
    pub fn parsed_default_view(&self) -> Option<CalendarView> {
        self.default_view
            .as_deref()
            .and_then(CalendarView::from_config_str)
    }

    /// Effective `show_declined` setting (defaults to `true`).
    pub fn effective_show_declined(&self) -> bool {
        self.show_declined.unwrap_or(true)
    }

    /// Required Google OAuth scopes for `cal-dash`.
    pub fn required_scopes(&self) -> Vec<String> {
        let mut scopes = vec![SCOPE_CALENDAR.to_string()];
        if self.enable_contacts {
            scopes.push(SCOPE_CONTACTS_READONLY.to_string());
            scopes.push(SCOPE_CONTACTS_OTHER_READONLY.to_string());
        }
        scopes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_paths_use_unified_google_auth_and_account_isolation() {
        let base_cfg = PathBuf::from("/tmp/cfg");
        let base_data = PathBuf::from("/tmp/data");
        let base_cache = PathBuf::from("/tmp/cache");

        let default_paths = AppPaths::from_roots(
            base_cfg.clone(),
            base_data.clone(),
            base_cache.clone(),
            None,
        );
        assert_eq!(
            default_paths.token_file,
            PathBuf::from("/tmp/cfg/dash-suite/google/token.json")
        );
        assert_eq!(
            default_paths.config_file,
            PathBuf::from("/tmp/cfg/cal-dash/config.toml")
        );
        assert_eq!(
            default_paths.state_file,
            PathBuf::from("/tmp/data/cal-dash/state.json")
        );
        assert_eq!(
            default_paths.cache_file,
            PathBuf::from("/tmp/cache/cal-dash/cache.json")
        );

        let work = AppPaths::from_roots(base_cfg, base_data, base_cache, Some("work"));
        assert_eq!(
            work.token_file,
            PathBuf::from("/tmp/cfg/dash-suite/google/accounts/work/token.json")
        );
        assert_eq!(
            work.state_file,
            PathBuf::from("/tmp/data/cal-dash/accounts/work/state.json")
        );
        assert_eq!(
            work.cache_file,
            PathBuf::from("/tmp/cache/cal-dash/accounts/work/cache.json")
        );
    }

    #[test]
    fn config_defaults_and_scopes() {
        let cfg = Config::default();
        assert_eq!(cfg.oauth_port, 8765);
        assert!(cfg.enable_contacts);
        assert!(cfg.effective_show_declined());
        assert_eq!(cfg.nl_command.binary, "agy");
        assert_eq!(cfg.nl_command.effort.as_deref(), Some("low"));
        assert_eq!(cfg.nl_command.timeout_secs, 45);
        assert_eq!(
            cfg.required_scopes(),
            vec![
                SCOPE_CALENDAR.to_string(),
                SCOPE_CONTACTS_READONLY.to_string(),
                SCOPE_CONTACTS_OTHER_READONLY.to_string(),
            ]
        );

        let no_contacts = Config {
            enable_contacts: false,
            ..Default::default()
        };
        assert_eq!(no_contacts.required_scopes(), vec![SCOPE_CALENDAR]);
    }
}
