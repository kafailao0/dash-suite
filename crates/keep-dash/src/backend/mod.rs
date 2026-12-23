pub mod cli;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::model::{Note, NoteColor, NoteKind};

pub use cli::CliBackend;

/// Authentication status reported by a backend's `auth-status` or `login` operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AuthStatus {
    pub authenticated: bool,
    #[serde(default)]
    pub email: Option<String>,
}

/// Returns `true` when an error indicates the backend requires user sign-in.
pub fn is_auth_required_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("not_authenticated")
        || lower.contains("not authenticated")
        || lower.contains("auth required")
        || lower.contains("token missing")
}

/// Request payload for creating a new note or checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CreateNoteRequest {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: NoteKind,
    #[serde(default)]
    pub body: String,
    /// Initial checklist items as `(text, checked)` pairs when `kind == NoteKind::Checklist`.
    #[serde(default)]
    pub items: Vec<(String, bool)>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub color: NoteColor,
    #[serde(default)]
    pub labels: Vec<String>,
}

/// Request payload for updating a note's title, body, and/or labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateNoteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
}

/// Minimal deterministic reconciliation step emitted by [`crate::diff::diff_checklist`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", content = "value", rename_all = "kebab-case")]
pub enum ChecklistSyncStep {
    UpdateTitle(String),
    RemoveItems(Vec<String>),
    AddItem {
        text: String,
        checked: bool,
        index: Option<usize>,
    },
    SetItemsChecked(Vec<(String, bool)>),
    UpdateItem {
        item_id: String,
        text: String,
    },
    ReorderItems(Vec<String>),
}

/// Per-note async lock pool ensuring concurrent mutations on the same `note_id`
/// execute strictly serially while different notes proceed in parallel.
#[derive(Debug, Default)]
pub struct NoteLockPool {
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl NoteLockPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return (creating if absent) the async mutex guarding `note_id`.
    pub fn lock_for(&self, note_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(note_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Acquire an owned async lock guard for `note_id`.
    pub async fn acquire(&self, note_id: &str) -> OwnedMutexGuard<()> {
        let lock = self.lock_for(note_id);
        lock.lock_owned().await
    }
}

/// Storage backend abstraction for `keep-dash` (implemented by [`CliBackend`]).
#[async_trait]
pub trait NoteBackend: Send + Sync {
    async fn auth_status(&self) -> Result<AuthStatus>;
    async fn login(&self, email: &str, token: &str) -> Result<AuthStatus>;
    async fn list(&self) -> Result<Vec<Note>>;
    async fn get(&self, note_id: &str) -> Result<Note>;
    async fn search(&self, query: &str) -> Result<Vec<Note>>;
    async fn create(&self, req: CreateNoteRequest) -> Result<Note>;
    async fn update(&self, note_id: &str, req: UpdateNoteRequest) -> Result<Note>;
    async fn add_item(
        &self,
        note_id: &str,
        text: &str,
        checked: bool,
        index: Option<usize>,
    ) -> Result<Note>;
    async fn update_item(&self, note_id: &str, item_id: &str, text: &str) -> Result<Note>;
    async fn remove_item(&self, note_id: &str, item_id: &str) -> Result<Note>;
    async fn set_items_checked(&self, note_id: &str, updates: &[(String, bool)]) -> Result<Note>;
    async fn reorder_items(&self, note_id: &str, item_ids: &[String]) -> Result<Note>;
    async fn pin(&self, note_id: &str) -> Result<Note>;
    async fn unpin(&self, note_id: &str) -> Result<Note>;
    async fn set_color(&self, note_id: &str, color: NoteColor) -> Result<Note>;
    async fn archive(&self, note_id: &str) -> Result<Note>;
    async fn unarchive(&self, note_id: &str) -> Result<Note>;
    async fn trash(&self, note_id: &str) -> Result<Note>;
    async fn untrash(&self, note_id: &str) -> Result<Note>;
    async fn delete(&self, note_id: &str) -> Result<()>;

    /// Apply a sequence of checklist reconciliation steps.
    ///
    /// Defaults to executing steps sequentially via the trait methods;
    /// [`CliBackend`] overrides this for single-process batch/JSONL execution.
    async fn apply_checklist_steps(
        &self,
        note_id: &str,
        steps: &[ChecklistSyncStep],
    ) -> Result<Note> {
        if steps.is_empty() {
            return self.get(note_id).await;
        }
        let mut latest = None;
        for step in steps {
            match step {
                ChecklistSyncStep::UpdateTitle(title) => {
                    latest = Some(
                        self.update(
                            note_id,
                            UpdateNoteRequest {
                                title: Some(title.clone()),
                                body: None,
                                labels: None,
                            },
                        )
                        .await?,
                    );
                }
                ChecklistSyncStep::RemoveItems(ids) => {
                    for item_id in ids {
                        latest = Some(self.remove_item(note_id, item_id).await?);
                    }
                }
                ChecklistSyncStep::AddItem {
                    text,
                    checked,
                    index,
                } => {
                    latest = Some(self.add_item(note_id, text, *checked, *index).await?);
                }
                ChecklistSyncStep::SetItemsChecked(updates) => {
                    if !updates.is_empty() {
                        latest = Some(self.set_items_checked(note_id, updates).await?);
                    }
                }
                ChecklistSyncStep::UpdateItem { item_id, text } => {
                    latest = Some(self.update_item(note_id, item_id, text).await?);
                }
                ChecklistSyncStep::ReorderItems(order) => {
                    latest = Some(self.reorder_items(note_id, order).await?);
                }
            }
        }
        match latest {
            Some(note) => Ok(note),
            None => self.get(note_id).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn auth_required_error_detection_matches_expected_phrases() {
        assert!(is_auth_required_error(&anyhow!(
            "NOT_AUTHENTICATED: sign in with Google Keep"
        )));
        assert!(is_auth_required_error(&anyhow!(
            "User is Not Authenticated"
        )));
        assert!(is_auth_required_error(&anyhow!("auth required for list")));
        assert!(is_auth_required_error(&anyhow!("master token missing")));
        assert!(!is_auth_required_error(&anyhow!("network timeout")));
    }
}
