use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_READING_WIDTH: u16 = 88;
pub const CATEGORY_SEEN_DWELL_DURATION: Duration = Duration::from_millis(1500);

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
    #[serde(default)]
    pub category_last_seen_epoch: HashMap<String, i64>,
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
            category_last_seen_epoch: HashMap::new(),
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

    /// Record the latest seen epoch timestamp (seconds) for a category tab after dwell.
    /// Returns `true` if the stored timestamp was newly inserted or advanced.
    pub fn mark_category_seen(&mut self, category_name: &str, epoch_secs: i64) -> bool {
        let key = category_name.trim().to_string();
        if key.is_empty() {
            return false;
        }
        match self.category_last_seen_epoch.get_mut(&key) {
            Some(existing) if *existing >= epoch_secs => false,
            Some(existing) => {
                *existing = epoch_secs;
                true
            }
            None => {
                self.category_last_seen_epoch.insert(key, epoch_secs);
                true
            }
        }
    }

    /// Return the last-seen epoch timestamp (seconds) for a category tab, if recorded.
    pub fn category_last_seen(&self, category_name: &str) -> Option<i64> {
        self.category_last_seen_epoch
            .get(category_name.trim())
            .copied()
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

    #[test]
    fn category_last_seen_tracks_monotonic_epoch() {
        let mut state = AppState::default();
        assert_eq!(CATEGORY_SEEN_DWELL_DURATION, Duration::from_millis(1500));
        assert_eq!(state.category_last_seen("Updates"), None);

        assert!(state.mark_category_seen("Updates", 1_700_000_000));
        assert_eq!(state.category_last_seen("Updates"), Some(1_700_000_000));
        // Older or equal timestamp does not overwrite
        assert!(!state.mark_category_seen("Updates", 1_700_000_000));
        assert!(!state.mark_category_seen("Updates", 1_600_000_000));
        // Newer timestamp advances
        assert!(state.mark_category_seen("Updates", 1_700_000_500));
        assert_eq!(state.category_last_seen("Updates"), Some(1_700_000_500));
    }
}
