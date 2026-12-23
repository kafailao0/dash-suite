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
    #[serde(default)]
    pub search_history: Vec<String>,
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
            search_history: Vec::new(),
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

    /// Record a server search query in persistent history (trimmed, deduplicated, most-recent
    /// first, capped at 50 entries).
    pub fn push_search_history(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        self.search_history.retain(|q| q != trimmed);
        self.search_history.insert(0, trimmed.to_string());
        self.search_history.truncate(50);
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

    #[test]
    fn search_history_deduplicates_trims_and_caps_at_50() {
        let mut state = AppState::default();
        state.push_search_history("   ");
        assert!(state.search_history.is_empty());

        state.push_search_history("  from:alice  ");
        state.push_search_history("has:attachment");
        state.push_search_history("from:alice");
        assert_eq!(
            state.search_history,
            vec!["from:alice".to_string(), "has:attachment".to_string()]
        );

        for i in 0..60 {
            state.push_search_history(&format!("query-{i}"));
        }
        assert_eq!(state.search_history.len(), 50);
        assert_eq!(state.search_history[0], "query-59");
        assert_eq!(state.search_history[49], "query-10");
    }
}
