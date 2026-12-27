//! XDG paths and TOML configuration for `drive-dash`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use dash_auth::{expand_tilde, sanitize_account_name, GoogleAuthPaths, DEFAULT_OAUTH_PORT};
use serde::{Deserialize, Serialize};

const APP_NAME: &str = "drive-dash";

/// Resolved XDG Base Directory paths for `drive-dash`, sharing Google OAuth credentials
/// with `gmail-dash` via `$XDG_CONFIG_HOME/dash-suite/google/`.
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
    pub blob_cache_dir: PathBuf,
    pub edit_tmp_dir: PathBuf,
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
        let metadata_cache_file = cache_dir.join("metadata.json");
        let blob_cache_dir = cache_dir.join("blobs");
        let edit_tmp_dir = cache_dir.join("edit");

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
            blob_cache_dir,
            edit_tmp_dir,
        }
    }

    /// Ensure all required directories exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        self.auth.ensure_dir()?;
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.blob_cache_dir,
            &self.edit_tmp_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

/// File & folder icon rendering style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IconStyle {
    #[default]
    Nerd,
    Unicode,
    Ascii,
}

/// Preferred default export extensions for Google Workspace native files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFormatDefaults {
    #[serde(default = "default_doc_ext")]
    pub docs: String,
    #[serde(default = "default_sheet_ext")]
    pub sheets: String,
    #[serde(default = "default_slide_ext")]
    pub slides: String,
}

fn default_doc_ext() -> String {
    "pdf".to_string()
}

fn default_sheet_ext() -> String {
    "xlsx".to_string()
}

fn default_slide_ext() -> String {
    "pdf".to_string()
}

impl Default for ExportFormatDefaults {
    fn default() -> Self {
        Self {
            docs: default_doc_ext(),
            sheets: default_sheet_ext(),
            slides: default_slide_ext(),
        }
    }
}

/// User configuration loaded from `$XDG_CONFIG_HOME/drive-dash/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub client_secret_path: Option<PathBuf>,
    #[serde(default = "default_oauth_port")]
    pub oauth_port: u16,
    #[serde(default)]
    pub download_dir: Option<PathBuf>,
    #[serde(default)]
    pub icons: IconStyle,
    #[serde(default = "default_true")]
    pub inline_images: bool,
    #[serde(default)]
    pub show_parent: bool,
    #[serde(default = "default_cache_max_mb")]
    pub cache_max_mb: u64,
    #[serde(default)]
    pub editor: Option<String>,
    #[serde(default)]
    pub open_command: Option<String>,
    #[serde(default)]
    pub export_formats: ExportFormatDefaults,
}

fn default_true() -> bool {
    true
}

fn default_oauth_port() -> u16 {
    DEFAULT_OAUTH_PORT
}

fn default_cache_max_mb() -> u64 {
    200
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_secret_path: None,
            oauth_port: default_oauth_port(),
            download_dir: None,
            icons: IconStyle::default(),
            inline_images: true,
            show_parent: false,
            cache_max_mb: default_cache_max_mb(),
            editor: None,
            open_command: None,
            export_formats: ExportFormatDefaults::default(),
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

    /// Resolve the default download directory (`config.download_dir` -> `~/Downloads` -> `.`).
    pub fn effective_download_dir(&self) -> PathBuf {
        if let Some(ref d) = self.download_dir {
            let expanded = expand_tilde(d);
            if !expanded.as_os_str().is_empty() {
                return expanded;
            }
        }
        dirs::download_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Resolve the effective external editor (`config.editor` -> `$VISUAL` -> `$EDITOR` -> `"nvim"`).
    pub fn effective_editor(&self) -> String {
        if let Some(ed) = &self.editor {
            if !ed.trim().is_empty() {
                return ed.clone();
            }
        }
        for var in ["VISUAL", "EDITOR"] {
            if let Ok(val) = env::var(var) {
                if !val.trim().is_empty() {
                    return val;
                }
            }
        }
        "nvim".to_string()
    }

    /// Required Google OAuth scopes for `drive-dash`.
    pub fn required_scopes(&self) -> Vec<String> {
        vec![dash_auth::SCOPE_DRIVE.to_string()]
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
            PathBuf::from("/tmp/cfg/drive-dash/config.toml")
        );

        let work = AppPaths::from_roots(base_cfg, base_data, base_cache, Some("work"));
        assert_eq!(
            work.token_file,
            PathBuf::from("/tmp/cfg/dash-suite/google/accounts/work/token.json")
        );
        assert_eq!(
            work.cache_dir,
            PathBuf::from("/tmp/cache/drive-dash/accounts/work")
        );
    }

    #[test]
    fn config_defaults_and_toml_round_trip() {
        let cfg = Config::default();
        assert_eq!(cfg.icons, IconStyle::Nerd);
        assert_eq!(cfg.cache_max_mb, 200);
        assert!(cfg.inline_images);
        assert_eq!(cfg.required_scopes(), vec![dash_auth::SCOPE_DRIVE]);

        let raw = r#"
icons = "unicode"
download_dir = "~/DriveDownloads"
cache_max_mb = 500
inline_images = false
editor = "hx"

[export_formats]
docs = "md"
sheets = "csv"
slides = "pptx"
"#;
        let parsed: Config = toml::from_str(raw).unwrap();
        assert_eq!(parsed.icons, IconStyle::Unicode);
        assert_eq!(parsed.cache_max_mb, 500);
        assert!(!parsed.inline_images);
        assert_eq!(parsed.effective_editor(), "hx");
        assert_eq!(parsed.export_formats.docs, "md");
        assert_eq!(parsed.export_formats.sheets, "csv");
        assert_eq!(parsed.export_formats.slides, "pptx");
    }
}
