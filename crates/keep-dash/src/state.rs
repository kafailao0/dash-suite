use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::model::{NoteColor, NoteTab};

/// Maximum number of folded note IDs retained in persisted `state.json`.
pub const MAX_FOLDED_IDS: usize = 200;

fn default_hide_completed() -> bool {
    true
}

/// Persistent UI state stored at `$XDG_DATA_HOME/keep-dash/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppState {
    /// Ordered oldest-to-newest folded note IDs, capped at [`MAX_FOLDED_IDS`].
    #[serde(default)]
    pub folded_ids: Vec<String>,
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
            folded_ids: Vec::new(),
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
        let mut state: AppState = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse state file {}", path.display()))?;
        cap_folded_ids(&mut state.folded_ids);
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

        let mut to_save = self.clone();
        cap_folded_ids(&mut to_save.folded_ids);

        let json = serde_json::to_string_pretty(&to_save).context("failed to serialize state")?;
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
        self.folded_ids.iter().any(|id| id == note_id)
    }

    /// Mark `note_id` as folded (moving/appending it as most recent and enforcing
    /// [`MAX_FOLDED_IDS`]). Returns `true` if `note_id` was not previously folded.
    pub fn fold(&mut self, note_id: &str) -> bool {
        let was_folded = if let Some(pos) = self.folded_ids.iter().position(|id| id == note_id) {
            self.folded_ids.remove(pos);
            true
        } else {
            false
        };
        self.folded_ids.push(note_id.to_string());
        cap_folded_ids(&mut self.folded_ids);
        !was_folded
    }

    /// Unfold `note_id`. Returns `true` if it was previously folded.
    pub fn unfold(&mut self, note_id: &str) -> bool {
        let before = self.folded_ids.len();
        self.folded_ids.retain(|id| id != note_id);
        self.folded_ids.len() != before
    }

    /// Toggle folded state for `note_id`, returning the new folded state.
    pub fn toggle_fold(&mut self, note_id: &str) -> bool {
        if self.unfold(note_id) {
            false
        } else {
            self.fold(note_id);
            true
        }
    }

    /// Prune stale IDs not present in `valid_ids` and enforce [`MAX_FOLDED_IDS`].
    /// Returns `true` if `folded_ids` was modified.
    pub fn prune_folded_ids(&mut self, valid_ids: &HashSet<&str>) -> bool {
        let before = self.folded_ids.clone();
        self.folded_ids.retain(|id| valid_ids.contains(id.as_str()));
        cap_folded_ids(&mut self.folded_ids);
        self.folded_ids != before
    }

    /// Return a `HashSet` view of the currently folded note IDs.
    pub fn folded_id_set(&self) -> HashSet<String> {
        self.folded_ids.iter().cloned().collect()
    }
}

/// Deduplicate `ids` (keeping the newest occurrence of each ID) and drop oldest
/// entries from the front when the length exceeds [`MAX_FOLDED_IDS`].
fn cap_folded_ids(ids: &mut Vec<String>) {
    let mut seen = HashSet::with_capacity(ids.len());
    let mut deduped_rev = Vec::with_capacity(ids.len().min(MAX_FOLDED_IDS));
    for id in ids.iter().rev() {
        if seen.insert(id.clone()) {
            deduped_rev.push(id.clone());
            if deduped_rev.len() == MAX_FOLDED_IDS {
                break;
            }
        }
    }
    deduped_rev.reverse();
    *ids = deduped_rev;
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

    #[test]
    fn folded_ids_caps_at_max_and_prunes_stale_entries() {
        let mut state = AppState::default();
        for i in 0..(MAX_FOLDED_IDS + 25) {
            assert!(state.toggle_fold(&format!("note-{i}")));
        }
        assert_eq!(state.folded_ids.len(), MAX_FOLDED_IDS);
        // Oldest 25 entries (0..25) were evicted deterministically; newest retained
        assert!(!state.is_folded("note-0"));
        assert!(!state.is_folded("note-24"));
        assert!(state.is_folded("note-25"));
        assert!(state.is_folded(&format!("note-{}", MAX_FOLDED_IDS + 24)));

        // Pruning drops stale IDs not in valid_ids
        let valid: HashSet<&str> = ["note-25", "note-50", "note-999"].into_iter().collect();
        assert!(state.prune_folded_ids(&valid));
        assert_eq!(state.folded_ids, vec!["note-25", "note-50"]);
        // Second prune is a no-op
        assert!(!state.prune_folded_ids(&valid));

        // Loading an oversized state.json also enforces the 200-entry cap
        let dir = std::env::temp_dir().join(format!(
            "keep_dash_cap_test_{}_{}",
            std::process::id(),
            rand::thread_rng().gen::<u32>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        let oversized: Vec<String> = (0..(MAX_FOLDED_IDS + 10))
            .map(|i| format!("n-{i}"))
            .collect();
        fs::write(
            &path,
            serde_json::to_string(&serde_json::json!({ "folded_ids": oversized })).unwrap(),
        )
        .unwrap();
        let loaded = AppState::load(&path).unwrap();
        assert_eq!(loaded.folded_ids.len(), MAX_FOLDED_IDS);
        assert_eq!(loaded.folded_ids.first().map(String::as_str), Some("n-10"));
        assert_eq!(loaded.folded_ids.last().map(String::as_str), Some("n-209"));

        let _ = fs::remove_dir_all(&dir);
    }
}
