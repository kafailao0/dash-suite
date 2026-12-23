use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::model::{NoteColor, NoteTab};

fn default_hide_completed() -> bool {
    true
}

/// Persistent UI state stored at `$XDG_DATA_HOME/keep-dash/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default)]
    pub folded_ids: HashSet<String>,
    #[serde(default = "default_hide_completed")]
    pub hide_completed: bool,
    #[serde(default)]
    pub active_tab: NoteTab,
    #[serde(default)]
    pub color_filter: Option<NoteColor>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            folded_ids: HashSet::new(),
            hide_completed: true,
            active_tab: NoteTab::default(),
            color_filter: None,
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

    /// Atomically persist state to `path` via a same-directory temp file + rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create state directory {}", parent.display()))?;

        let json = serde_json::to_string_pretty(self).context("failed to serialize state")?;
        let suffix: u64 = rand::thread_rng().gen();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state.json");
        let tmp = parent.join(format!(".{file_name}.{suffix:016x}.tmp"));
        fs::write(&tmp, json)
            .with_context(|| format!("failed to write temp state file {}", tmp.display()))?;
        fs::rename(&tmp, path)
            .with_context(|| format!("failed to commit state file {}", path.display()))?;
        Ok(())
    }

    /// Return whether `note_id` is currently folded in card/list view.
    pub fn is_folded(&self, note_id: &str) -> bool {
        self.folded_ids.contains(note_id)
    }

    /// Toggle folded state for `note_id`, returning the new folded state.
    pub fn toggle_fold(&mut self, note_id: &str) -> bool {
        if self.folded_ids.remove(note_id) {
            false
        } else {
            self.folded_ids.insert(note_id.to_string());
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_atomic_save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "keep_dash_state_test_{}_{}",
            std::process::id(),
            rand::thread_rng().gen::<u32>()
        ));
        let path = dir.join("state.json");

        // Missing file loads default cleanly (with hide_completed = true)
        let default_state = AppState::load(&path).unwrap();
        assert_eq!(default_state, AppState::default());
        assert!(default_state.hide_completed);

        // Missing hide_completed field in JSON defaults to true, explicit false is preserved
        let from_empty: AppState = serde_json::from_str("{}").unwrap();
        assert!(from_empty.hide_completed);
        let from_false: AppState = serde_json::from_str(r#"{"hide_completed":false}"#).unwrap();
        assert!(!from_false.hide_completed);

        let mut state = AppState {
            hide_completed: false,
            active_tab: NoteTab::Lists,
            color_filter: Some(NoteColor::Teal),
            ..AppState::default()
        };
        assert!(state.toggle_fold("note-1"));
        assert!(state.is_folded("note-1"));
        assert!(!state.toggle_fold("note-1"));
        assert!(state.toggle_fold("note-2"));

        state.save(&path).unwrap();
        let reloaded = AppState::load(&path).unwrap();
        assert_eq!(reloaded, state);

        let _ = fs::remove_dir_all(&dir);
    }
}
