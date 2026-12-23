use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const APP_NAME: &str = "keep-dash";

/// Resolved XDG Base Directory paths for `keep-dash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_file: PathBuf,
    pub notes_dir: PathBuf,
    pub state_file: PathBuf,
}

impl AppPaths {
    /// Resolve XDG paths using `$XDG_CONFIG_HOME` and `$XDG_DATA_HOME` with
    /// `~/.config` and `~/.local/share` fallbacks.
    pub fn resolve() -> Result<Self> {
        let home = dirs::home_dir().context("could not determine home directory")?;

        let xdg_config = env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_data = env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));

        Ok(Self::from_roots(xdg_config, xdg_data))
    }

    /// Construct `AppPaths` from explicit XDG roots (useful for tests).
    pub fn from_roots(xdg_config: PathBuf, xdg_data: PathBuf) -> Self {
        let config_dir = xdg_config.join(APP_NAME);
        let data_dir = xdg_data.join(APP_NAME);
        let config_file = config_dir.join("config.toml");
        let notes_dir = data_dir.join("notes");
        let state_file = data_dir.join("state.json");

        Self {
            config_dir,
            data_dir,
            config_file,
            notes_dir,
            state_file,
        }
    }

    /// Create all application directories if they do not exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [&self.config_dir, &self.data_dir, &self.notes_dir] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }
        Ok(())
    }
}

/// Active storage backend kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    #[default]
    Markdown,
    Cli,
}

/// Configuration for the external JSON-over-stdio CLI backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CliBackendConfig {
    /// Command and base arguments (e.g. `["my-keep-bridge", "--json"]`).
    #[serde(default)]
    pub command: Vec<String>,
    /// Optional environment variables passed to the subprocess.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional extra arguments appended when invoking batch/JSONL mode.
    #[serde(default)]
    pub batch_args: Vec<String>,
}

/// User configuration loaded from `$XDG_CONFIG_HOME/keep-dash/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub backend: BackendKind,
    #[serde(default)]
    pub notes_dir: Option<PathBuf>,
    #[serde(default)]
    pub cli: CliBackendConfig,
    #[serde(default)]
    pub editor: Option<String>,
    #[serde(default)]
    pub open_command: Option<String>,
}

impl Config {
    /// Load configuration from `path`. Returns `Config::default()` if the file does not exist.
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

    /// Resolve the Markdown notes directory, expanding leading `~/` and falling back
    /// to `$XDG_DATA_HOME/keep-dash/notes/`.
    pub fn resolved_notes_dir(&self, paths: &AppPaths) -> PathBuf {
        match &self.notes_dir {
            Some(p) => expand_tilde(p),
            None => paths.notes_dir.clone(),
        }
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
}

fn expand_tilde(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix("~/") {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest);
            }
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_paths_use_xdg_layout() {
        let paths = AppPaths::from_roots(PathBuf::from("/tmp/cfg"), PathBuf::from("/tmp/data"));
        assert_eq!(
            paths.config_file,
            PathBuf::from("/tmp/cfg/keep-dash/config.toml")
        );
        assert_eq!(paths.notes_dir, PathBuf::from("/tmp/data/keep-dash/notes"));
        assert_eq!(
            paths.state_file,
            PathBuf::from("/tmp/data/keep-dash/state.json")
        );
    }

    #[test]
    fn config_defaults_and_toml_round_trip() {
        let default_cfg = Config::default();
        assert_eq!(default_cfg.backend, BackendKind::Markdown);
        assert!(default_cfg.notes_dir.is_none());
        assert!(default_cfg.cli.command.is_empty());

        let raw = r#"
backend = "cli"
notes_dir = "/tmp/my-notes"
editor = "hx"
open_command = "xdg-open"

[cli]
command = ["keep-bridge", "--stdio"]
batch_args = ["--batch"]

[cli.env]
KEEP_PROFILE = "personal"
"#;
        let parsed: Config = toml::from_str(raw).unwrap();
        assert_eq!(parsed.backend, BackendKind::Cli);
        assert_eq!(parsed.notes_dir, Some(PathBuf::from("/tmp/my-notes")));
        assert_eq!(parsed.effective_editor(), "hx");
        assert_eq!(parsed.open_command.as_deref(), Some("xdg-open"));
        assert_eq!(parsed.cli.command, vec!["keep-bridge", "--stdio"]);
        assert_eq!(parsed.cli.batch_args, vec!["--batch"]);
        assert_eq!(
            parsed.cli.env.get("KEEP_PROFILE").map(String::as_str),
            Some("personal")
        );

        let paths = AppPaths::from_roots(PathBuf::from("/tmp/cfg"), PathBuf::from("/tmp/data"));
        assert_eq!(
            default_cfg.resolved_notes_dir(&paths),
            PathBuf::from("/tmp/data/keep-dash/notes")
        );
        assert_eq!(
            parsed.resolved_notes_dir(&paths),
            PathBuf::from("/tmp/my-notes")
        );
    }
}
