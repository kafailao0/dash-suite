use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const DEFAULT_READING_WIDTH: u16 = 88;

/// Active single-column inbox list layout mode persisted between sessions.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    #[default]
    OneRow,
    TwoRow,
    Card,
}

impl LayoutMode {
    pub fn next(self) -> Self {
        match self {
            Self::OneRow => Self::TwoRow,
            Self::TwoRow => Self::Card,
            Self::Card => Self::OneRow,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OneRow => "1-Row",
            Self::TwoRow => "2-Row",
            Self::Card => "Card",
        }
    }
}

/// Persistent UI state stored under `$XDG_DATA_HOME/gmail-dash/state.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppState {
    #[serde(default)]
    pub layout: LayoutMode,
    #[serde(default)]
    pub dismissed_teasers: Vec<String>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default = "default_reading_width")]
    pub reading_width: u16,
    #[serde(default)]
    pub active_tab: usize,
}

fn default_reading_width() -> u16 {
    DEFAULT_READING_WIDTH
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            layout: LayoutMode::default(),
            dismissed_teasers: Vec::new(),
            unread_only: false,
            reading_width: default_reading_width(),
            active_tab: 0,
        }
    }
}

impl AppState {
    /// Load persisted state from `path`, returning `AppState::default()` if absent.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read state file {}", path.display()))?;
        let state: AppState = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse state file {}", path.display()))?;
        Ok(state)
    }

    /// Atomically persist state to `path`.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).context("failed to serialize state")?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)
            .with_context(|| format!("failed to write temp state file {}", tmp.display()))?;
        fs::rename(&tmp, path)
            .with_context(|| format!("failed to commit state file {}", path.display()))?;
        Ok(())
    }

    pub fn is_teaser_dismissed(&self, teaser_id: &str) -> bool {
        self.dismissed_teasers.iter().any(|t| t == teaser_id)
    }

    pub fn dismiss_teaser(&mut self, teaser_id: impl Into<String>) {
        let id = teaser_id.into();
        if !self.is_teaser_dismissed(&id) {
            self.dismissed_teasers.push(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_teaser_dismissal_and_layout_cycle() {
        let mut state = AppState::default();
        assert_eq!(state.layout, LayoutMode::OneRow);
        assert_eq!(state.layout.next(), LayoutMode::TwoRow);
        assert_eq!(state.layout.next().next(), LayoutMode::Card);
        assert_eq!(state.layout.next().next().next(), LayoutMode::OneRow);
        assert!(!state.is_teaser_dismissed("calendar"));
        state.dismiss_teaser("calendar");
        state.dismiss_teaser("calendar");
        assert!(state.is_teaser_dismissed("calendar"));
        assert_eq!(state.dismissed_teasers.len(), 1);
    }
}
