//! Persistent UI state saved to `$XDG_DATA_HOME/drive-dash/state.json`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{DriveRoot, SortOrder};

/// A breadcrumb segment inside a root tab's navigation stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreadcrumbSegment {
    pub id: String,
    pub name: String,
}

/// Persisted navigation state for a single top-level Drive root tab.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RootTabSavedState {
    /// Stack of entered folders starting with the root itself.
    #[serde(default)]
    pub stack: Vec<BreadcrumbSegment>,
    /// Last highlighted item ID per folder ID.
    #[serde(default)]
    pub cursor_by_folder: HashMap<String, String>,
}

/// Persistent UI state across restarts.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UiState {
    #[serde(default)]
    pub active_root: DriveRoot,
    #[serde(default)]
    pub sort: SortOrder,
    #[serde(default)]
    pub root_tabs: HashMap<String, RootTabSavedState>,
}

impl UiState {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(self).context("failed to serialize state")?;
        fs::write(&tmp, serialized)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_state_round_trip() {
        let base = std::env::temp_dir().join(format!(
            "drive-dash-state-test-{}",
            dash_auth::generate_state()
        ));
        let path = base.join("state.json");

        let mut st = UiState {
            active_root: DriveRoot::Starred,
            ..Default::default()
        };
        st.root_tabs.insert(
            "MyDrive".into(),
            RootTabSavedState {
                stack: vec![BreadcrumbSegment {
                    id: "root".into(),
                    name: "My Drive".into(),
                }],
                cursor_by_folder: HashMap::from([("root".into(), "file-1".into())]),
            },
        );
        st.save(&path).unwrap();

        let loaded = UiState::load(&path);
        assert_eq!(loaded.active_root, DriveRoot::Starred);
        assert_eq!(
            loaded
                .root_tabs
                .get("MyDrive")
                .and_then(|t| t.cursor_by_folder.get("root"))
                .map(String::as_str),
            Some("file-1")
        );

        let _ = fs::remove_dir_all(&base);
    }
}
