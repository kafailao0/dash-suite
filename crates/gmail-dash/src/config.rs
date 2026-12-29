use anyhow::{Context, Result};
use dash_auth::{expand_tilde, sanitize_account_name, GoogleAuthPaths};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const APP_NAME: &str = "gmail-dash";
pub const DEFAULT_OAUTH_PORT: u16 = 8765;
pub const DEFAULT_BADGE_TAB: &str = "Primary";

/// Resolved XDG Base Directory paths for `gmail-dash`, optionally isolated per account.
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
    pub attachments_dir: PathBuf,
}

impl AppPaths {
    /// Resolve XDG paths using `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_CACHE_HOME`
    /// with `~/.config`, `~/.local/share`, and `~/.cache` fallbacks.
    ///
    /// Also moves legacy `$XDG_CONFIG_HOME/gmail-dash/{client_secret,token}.json` into
    /// the unified `$XDG_CONFIG_HOME/dash-suite/google/` store on first run.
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

    /// Construct `AppPaths` from explicit XDG base directories (useful for testing).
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
        let attachments_dir = cache_dir.join("attachments");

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
            attachments_dir,
        }
    }

    /// Create all required application directories if they do not exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        self.auth.ensure_dir()?;
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.attachments_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

/// Configuration for a single Gmail tab/view.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TabConfig {
    pub name: String,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_id: Option<String>,
}

impl TabConfig {
    /// Return `(query, label_ids)` for Gmail API `threads.list` filtering.
    ///
    /// - When `query` is non-empty, prefer `q=<query>` (matching Gmail Web's exact
    ///   `in:inbox category:primary` behavior across all account types).
    /// - Only fall back to `labelIds` when `query` is empty and `label_id` is set.
    ///   (`label_id` is still retained on `TabConfig` for label mutations/routing.)
    pub fn api_filter(&self) -> (Option<&str>, Vec<&str>) {
        let q = self.query.trim();
        if !q.is_empty() {
            return (Some(q), Vec::new());
        }
        if let Some(ref label) = self.label_id {
            let trimmed = label.trim();
            if !trimmed.is_empty() {
                if trimmed.starts_with("CATEGORY_") {
                    return (None, vec!["INBOX", trimmed]);
                }
                return (None, vec![trimmed]);
            }
        }
        (None, Vec::new())
    }
}

/// Optional `[ai]` settings for `gmail-dash` AI features (`q` chord, summary, draft/revise, NL search).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default = "default_ai_binary")]
    pub binary: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_ai_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_ai_binary() -> String {
    "agy".to_string()
}

fn default_ai_timeout_secs() -> u64 {
    45
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            binary: default_ai_binary(),
            model: None,
            effort: None,
            timeout_secs: default_ai_timeout_secs(),
        }
    }
}

impl AiConfig {
    pub fn to_agy_run_config(&self) -> dash_ui::ai::AgyRunConfig {
        dash_ui::ai::AgyRunConfig {
            binary: self.binary.clone(),
            model: Some(
                self.model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(dash_ui::ai::DEFAULT_FAST_MODEL)
                    .to_string(),
            ),
            effort: self.effort.clone(),
            timeout_secs: self.timeout_secs,
            conversation_id: None,
            disable_slash_commands: true,
        }
    }
}

/// User configuration loaded from `config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub client_secret_path: Option<PathBuf>,
    #[serde(default = "default_oauth_port")]
    pub oauth_port: u16,
    #[serde(default)]
    pub open_command: Option<String>,
    #[serde(default)]
    pub editor: Option<String>,
    #[serde(default = "default_badge_tab")]
    pub badge_tab: String,
    #[serde(default)]
    pub enable_calendar: bool,
    #[serde(default)]
    pub enable_drive: bool,
    #[serde(default)]
    pub enable_contacts: bool,
    #[serde(default)]
    pub enable_filters: bool,
    #[serde(default = "default_true")]
    pub inline_images: bool,
    #[serde(default = "default_tabs")]
    pub tabs: Vec<TabConfig>,
    #[serde(default)]
    pub ai: AiConfig,
}

fn default_true() -> bool {
    true
}

fn default_oauth_port() -> u16 {
    DEFAULT_OAUTH_PORT
}

fn default_badge_tab() -> String {
    DEFAULT_BADGE_TAB.to_string()
}

pub fn default_tabs() -> Vec<TabConfig> {
    vec![
        TabConfig {
            name: "Primary".to_string(),
            query: "in:inbox category:primary".to_string(),
            label_id: Some("CATEGORY_PERSONAL".to_string()),
        },
        TabConfig {
            name: "Updates".to_string(),
            query: "in:inbox category:updates".to_string(),
            label_id: Some("CATEGORY_UPDATES".to_string()),
        },
        TabConfig {
            name: "Forums".to_string(),
            query: "in:inbox category:forums".to_string(),
            label_id: Some("CATEGORY_FORUMS".to_string()),
        },
        TabConfig {
            name: "Social".to_string(),
            query: "in:inbox category:social".to_string(),
            label_id: Some("CATEGORY_SOCIAL".to_string()),
        },
        TabConfig {
            name: "Promotions".to_string(),
            query: "in:inbox category:promotions".to_string(),
            label_id: Some("CATEGORY_PROMOTIONS".to_string()),
        },
        TabConfig {
            name: "Starred".to_string(),
            query: "is:starred".to_string(),
            label_id: Some("STARRED".to_string()),
        },
        TabConfig {
            name: "Sent".to_string(),
            query: "in:sent".to_string(),
            label_id: Some("SENT".to_string()),
        },
        TabConfig {
            name: "Drafts".to_string(),
            query: "in:drafts".to_string(),
            label_id: Some("DRAFT".to_string()),
        },
    ]
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_secret_path: None,
            oauth_port: default_oauth_port(),
            open_command: None,
            editor: None,
            badge_tab: default_badge_tab(),
            enable_calendar: false,
            enable_drive: false,
            enable_contacts: false,
            enable_filters: false,
            inline_images: true,
            tabs: default_tabs(),
            ai: AiConfig::default(),
        }
    }
}

impl Config {
    /// Load configuration from `path`. Returns `Config::default()` if the file does not exist.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML config {}", path.display()))?;
        if cfg.tabs.is_empty() {
            cfg.tabs = default_tabs();
        }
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

    /// Resolve `client_secret_path`, expanding leading `~/` and falling back to
    /// the unified `$XDG_CONFIG_HOME/dash-suite/google/client_secret.json`.
    ///
    /// If `config.toml` still points to the legacy `$XDG_CONFIG_HOME/gmail-dash/client_secret.json`
    /// that was auto-moved to `dash-suite/google/`, transparently returns the unified path.
    pub fn resolved_client_secret_path(&self, paths: &AppPaths) -> PathBuf {
        match &self.client_secret_path {
            Some(p) => {
                let expanded = expand_tilde(p);
                let legacy = paths.config_dir.join("client_secret.json");
                if expanded == legacy
                    && !expanded.exists()
                    && paths.auth.client_secret_file.exists()
                {
                    paths.auth.client_secret_file.clone()
                } else {
                    expanded
                }
            }
            None => paths.auth.client_secret_file.clone(),
        }
    }

    /// Resolve the effective external editor (`config.editor` -> `$EDITOR` -> `$VISUAL` -> `"vi"`).
    pub fn effective_editor(&self) -> String {
        dash_ui::terminal::resolve_editor_cmd(self.editor.as_deref())
    }

    /// Return the OAuth scopes required for the enabled features.
    pub fn required_scopes(&self) -> Vec<String> {
        let mut scopes = vec![crate::auth::SCOPE_GMAIL_MODIFY.to_string()];
        if self.enable_calendar {
            scopes.push(crate::auth::SCOPE_CALENDAR_EVENTS.to_string());
        }
        if self.enable_drive {
            scopes.push(crate::auth::SCOPE_DRIVE.to_string());
        }
        if self.enable_contacts {
            scopes.push(crate::auth::SCOPE_CONTACTS_READONLY.to_string());
            scopes.push(crate::auth::SCOPE_CONTACTS_OTHER_READONLY.to_string());
        }
        if self.enable_filters {
            scopes.push(crate::auth::SCOPE_GMAIL_SETTINGS_BASIC.to_string());
        }
        scopes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_eight_expected_tabs() {
        let cfg = Config::default();
        assert_eq!(cfg.oauth_port, 8765);
        assert_eq!(cfg.badge_tab, "Primary");
        assert!(!cfg.enable_calendar);
        assert!(!cfg.enable_drive);
        assert!(!cfg.enable_contacts);
        assert_eq!(cfg.tabs.len(), 8);
        assert_eq!(cfg.tabs[0].name, "Primary");
        assert_eq!(cfg.tabs[0].query, "in:inbox category:primary");
        assert_eq!(cfg.tabs[7].name, "Drafts");
        assert_eq!(cfg.tabs[7].query, "in:drafts");
    }

    #[test]
    fn account_isolation_separates_xdg_dirs() {
        let base_cfg = PathBuf::from("/tmp/xdg-cfg");
        let base_data = PathBuf::from("/tmp/xdg-data");
        let base_cache = PathBuf::from("/tmp/xdg-cache");

        let default_paths = AppPaths::from_roots(
            base_cfg.clone(),
            base_data.clone(),
            base_cache.clone(),
            None,
        );
        let work_paths = AppPaths::from_roots(base_cfg, base_data, base_cache, Some("work"));

        assert_eq!(
            default_paths.config_dir,
            PathBuf::from("/tmp/xdg-cfg/gmail-dash")
        );
        assert_eq!(
            work_paths.config_dir,
            PathBuf::from("/tmp/xdg-cfg/gmail-dash/accounts/work")
        );
        assert_eq!(
            work_paths.state_file,
            PathBuf::from("/tmp/xdg-data/gmail-dash/accounts/work/state.json")
        );
        assert_eq!(
            work_paths.cache_file,
            PathBuf::from("/tmp/xdg-cache/gmail-dash/accounts/work/cache.json")
        );
    }

    #[test]
    fn required_scopes_reflect_feature_flags() {
        let mut cfg = Config::default();
        assert_eq!(cfg.required_scopes(), vec![crate::auth::SCOPE_GMAIL_MODIFY]);

        cfg.enable_calendar = true;
        cfg.enable_drive = true;
        cfg.enable_contacts = true;
        cfg.enable_filters = true;
        let scopes = cfg.required_scopes();
        assert_eq!(scopes.len(), 6);
        assert!(scopes.contains(&crate::auth::SCOPE_CALENDAR_EVENTS.to_string()));
        assert!(scopes.contains(&crate::auth::SCOPE_DRIVE.to_string()));
        assert!(scopes.contains(&crate::auth::SCOPE_CONTACTS_READONLY.to_string()));
        assert!(scopes.contains(&crate::auth::SCOPE_CONTACTS_OTHER_READONLY.to_string()));
        assert!(scopes.contains(&crate::auth::SCOPE_GMAIL_SETTINGS_BASIC.to_string()));
    }

    #[test]
    fn tab_config_api_filter_prefers_query_with_label_fallback() {
        let tabs = default_tabs();
        // Default tabs have non-empty query -> prefer `q=` so Gmail Web classification matches
        assert_eq!(
            tabs[0].api_filter(),
            (Some("in:inbox category:primary"), Vec::new())
        );
        assert_eq!(
            tabs[1].api_filter(),
            (Some("in:inbox category:updates"), Vec::new())
        );
        assert_eq!(tabs[5].api_filter(), (Some("is:starred"), Vec::new()));

        // Empty query with CATEGORY_* label_id -> falls back to INBOX + label_id
        let label_only_cat = TabConfig {
            name: "Updates".to_string(),
            query: "   ".to_string(),
            label_id: Some("CATEGORY_UPDATES".to_string()),
        };
        assert_eq!(
            label_only_cat.api_filter(),
            (None, vec!["INBOX", "CATEGORY_UPDATES"])
        );

        // Empty query with system/custom label_id -> falls back to [label_id]
        let label_only_sys = TabConfig {
            name: "Starred".to_string(),
            query: String::new(),
            label_id: Some("STARRED".to_string()),
        };
        assert_eq!(label_only_sys.api_filter(), (None, vec!["STARRED"]));
    }
}
