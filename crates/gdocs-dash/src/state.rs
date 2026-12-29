//! Local persistent UI state saved to `$XDG_DATA_HOME/gdocs-dash/state.json`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use crate::ai::AiThread;
use crate::model::{DashboardTab, DriveComment, DriveFile, DriveUser, FileKind, TypeFilter};

/// Automatic attention staleness cutoff (30 days in seconds).
pub const MAX_ATTENTION_AGE_SECS: i64 = 30 * 24 * 3600;

/// Snooze duration presets in the snooze modal (`z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozePreset {
    OneDay,
    ThreeDays,
    SevenDays,
    ThirtyDays,
    OneHundredTwentyDays,
    ThreeHundredSixtyDays,
    Indefinite,
}

impl SnoozePreset {
    pub const ALL: [SnoozePreset; 7] = [
        SnoozePreset::OneDay,
        SnoozePreset::ThreeDays,
        SnoozePreset::SevenDays,
        SnoozePreset::ThirtyDays,
        SnoozePreset::OneHundredTwentyDays,
        SnoozePreset::ThreeHundredSixtyDays,
        SnoozePreset::Indefinite,
    ];

    pub fn hotkey(self) -> char {
        match self {
            Self::OneDay => '1',
            Self::ThreeDays => '2',
            Self::SevenDays => '3',
            Self::ThirtyDays => '4',
            Self::OneHundredTwentyDays => '5',
            Self::ThreeHundredSixtyDays => '6',
            Self::Indefinite => 'z',
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OneDay => "1 day",
            Self::ThreeDays => "3 days",
            Self::SevenDays => "7 days",
            Self::ThirtyDays => "30 days",
            Self::OneHundredTwentyDays => "120 days",
            Self::ThreeHundredSixtyDays => "360 days",
            Self::Indefinite => "Indefinite (∞)",
        }
    }

    pub fn wake_time(self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            Self::OneDay => Some(now + Duration::days(1)),
            Self::ThreeDays => Some(now + Duration::days(3)),
            Self::SevenDays => Some(now + Duration::days(7)),
            Self::ThirtyDays => Some(now + Duration::days(30)),
            Self::OneHundredTwentyDays => Some(now + Duration::days(120)),
            Self::ThreeHundredSixtyDays => Some(now + Duration::days(360)),
            Self::Indefinite => None,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Persistent snooze metadata for a single file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnoozeEntry {
    /// Wake-up timestamp (`None` = indefinite `∞`).
    #[serde(default)]
    pub wake_at: Option<DateTime<Utc>>,
    /// When `true`, automatically unsnooze if remote `modifiedTime` advances past
    /// `snoozed_modified_time`.
    #[serde(default = "default_true")]
    pub wake_on_updates: bool,
    /// Remote `modifiedTime` captured at snooze time.
    #[serde(default)]
    pub snoozed_modified_time: Option<DateTime<Utc>>,
}

impl SnoozeEntry {
    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        match self.wake_at {
            None => true,
            Some(wake) => wake > now,
        }
    }

    /// Concise remaining duration badge (e.g., `3d`, `12h`, `∞`).
    pub fn remaining_label(&self, now: DateTime<Utc>) -> String {
        let Some(wake) = self.wake_at else {
            return "∞".to_string();
        };
        let diff = wake.signed_duration_since(now);
        if diff.num_seconds() <= 0 {
            "0m".to_string()
        } else if diff.num_hours() < 1 {
            format!("{}m", diff.num_minutes().max(1))
        } else if diff.num_days() < 1 {
            format!("{}h", diff.num_hours())
        } else {
            format!("{}d", diff.num_days())
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SnoozeEntryWire {
    Entry(SnoozeEntry),
    LegacyTimestamp(DateTime<Utc>),
}

fn deserialize_snoozed<'de, D>(deserializer: D) -> Result<HashMap<String, SnoozeEntry>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = HashMap::<String, SnoozeEntryWire>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .map(|(k, v)| {
            let entry = match v {
                SnoozeEntryWire::Entry(e) => e,
                SnoozeEntryWire::LegacyTimestamp(ts) => SnoozeEntry {
                    wake_at: Some(ts),
                    wake_on_updates: true,
                    snoozed_modified_time: None,
                },
            };
            (k, entry)
        })
        .collect())
}

/// Persistent per-sheet viewport cursor memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SheetCursorMemory {
    pub sheet_id: i64,
    pub row: usize,
    pub col: usize,
}

/// One-shot active view state persisted across `Esc -> r` and `SIGUSR1` restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartViewState {
    pub file_id: String,
    pub kind: FileKind,
    #[serde(default)]
    pub single_file_mode: bool,
    #[serde(default)]
    pub doc_tab_idx: Option<usize>,
    #[serde(default)]
    pub doc_cursor_line: Option<usize>,
    #[serde(default)]
    pub sheet_gid: Option<i64>,
    #[serde(default)]
    pub sheet_row: Option<usize>,
    #[serde(default)]
    pub sheet_col: Option<usize>,
}

/// Persistent UI & local triage state across restarts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default)]
    pub active_tab: DashboardTab,
    #[serde(default)]
    pub type_filter: TypeFilter,
    /// Map of `file_id -> SnoozeEntry` for locally snoozed files.
    #[serde(default, deserialize_with = "deserialize_snoozed")]
    pub snoozed: HashMap<String, SnoozeEntry>,
    /// Files explicitly marked unread by the user (`m`).
    #[serde(default)]
    pub forced_unread: HashSet<String>,
    /// Local last-viewed timestamp per file (updated on open / `O` / `m` mark-read).
    #[serde(default)]
    pub last_viewed: HashMap<String, DateTime<Utc>>,
    /// Comment IDs (with latest activity stamp) marked seen per file.
    #[serde(default)]
    pub seen_for_me_comments: HashMap<String, HashSet<String>>,
    /// Collapse state of the `Recently Viewed & Active` dashboard section.
    #[serde(default)]
    pub collapsed_recent: bool,
    /// Collapse state of the `Other / Snoozed` dashboard section (collapsed by default).
    #[serde(default = "default_true")]
    pub collapsed_snoozed: bool,
    /// Recently opened file IDs (most recent first).
    #[serde(default)]
    pub recent_opened: Vec<String>,
    /// Last cursor line per Google Doc ID.
    #[serde(default)]
    pub doc_cursors: HashMap<String, usize>,
    /// Last active tab index per Google Doc ID.
    #[serde(default)]
    pub doc_tabs: HashMap<String, usize>,
    /// Last active tab & cell per Google Sheet ID.
    #[serde(default)]
    pub sheet_cursors: HashMap<String, SheetCursorMemory>,
    /// One-shot active view restore across live restarts (`Esc -> r` / `SIGUSR1`).
    #[serde(default)]
    pub restart_restore: Option<RestartViewState>,
    /// Persisted local `✦ AI` Q&A threads per document/spreadsheet ID.
    #[serde(default)]
    pub ai_threads: HashMap<String, Vec<AiThread>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            active_tab: DashboardTab::default(),
            type_filter: TypeFilter::default(),
            snoozed: HashMap::new(),
            forced_unread: HashSet::new(),
            last_viewed: HashMap::new(),
            seen_for_me_comments: HashMap::new(),
            collapsed_recent: false,
            collapsed_snoozed: true,
            recent_opened: Vec::new(),
            doc_cursors: HashMap::new(),
            doc_tabs: HashMap::new(),
            sheet_cursors: HashMap::new(),
            restart_restore: None,
            ai_threads: HashMap::new(),
        }
    }
}

/// Stable fingerprint for a comment's latest state so a new reply resurfaces attention.
pub fn comment_seen_token(comment: &DriveComment) -> String {
    let ts = comment
        .latest_activity()
        .map(|d| d.timestamp())
        .unwrap_or(0);
    format!("{}:{ts}", comment.id)
}

impl AppState {
    pub fn load(path: &Path) -> Self {
        let mut state: Self = fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        state.prune_expired_snoozes(Utc::now());
        state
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

    pub fn prune_expired_snoozes(&mut self, now: DateTime<Utc>) -> bool {
        let before = self.snoozed.len();
        self.snoozed.retain(|_, entry| entry.is_active(now));
        self.snoozed.len() != before
    }

    /// Auto-wake snoozed files whose `wake_on_updates` is enabled and remote `modifiedTime` changed.
    pub fn auto_wake_updated_files(&mut self, files: &[DriveFile], now: DateTime<Utc>) -> bool {
        let mut changed = self.prune_expired_snoozes(now);
        for file in files {
            let should_wake = self.snoozed.get(&file.id).is_some_and(|entry| {
                entry.wake_on_updates
                    && match (file.modified_time, entry.snoozed_modified_time) {
                        (Some(cur), Some(prev)) => cur > prev,
                        _ => false,
                    }
            });
            if should_wake {
                self.snoozed.remove(&file.id);
                changed = true;
            }
        }
        changed
    }

    pub fn is_snoozed(&self, file_id: &str, now: DateTime<Utc>) -> bool {
        self.snoozed
            .get(file_id)
            .is_some_and(|entry| entry.is_active(now))
    }

    pub fn snooze_entry(&self, file_id: &str, now: DateTime<Utc>) -> Option<&SnoozeEntry> {
        self.snoozed
            .get(file_id)
            .filter(|entry| entry.is_active(now))
    }

    pub fn snooze(
        &mut self,
        file_id: impl Into<String>,
        wake_at: Option<DateTime<Utc>>,
        wake_on_updates: bool,
        snoozed_modified_time: Option<DateTime<Utc>>,
    ) {
        self.snoozed.insert(
            file_id.into(),
            SnoozeEntry {
                wake_at,
                wake_on_updates,
                snoozed_modified_time,
            },
        );
    }

    pub fn unsnooze(&mut self, file_id: &str) -> bool {
        self.snoozed.remove(file_id).is_some()
    }

    pub fn record_opened(&mut self, file_id: &str) {
        self.recent_opened.retain(|id| id != file_id);
        self.recent_opened.insert(0, file_id.to_string());
        self.recent_opened.truncate(50);
    }

    /// Mark a file as read/viewed locally and mark all current `for_me` open comments seen.
    pub fn mark_read(
        &mut self,
        file_id: &str,
        comments: Option<&[DriveComment]>,
        me: Option<&DriveUser>,
        now: DateTime<Utc>,
    ) {
        self.forced_unread.remove(file_id);
        self.last_viewed.insert(file_id.to_string(), now);
        if let Some(list) = comments {
            let entry = self
                .seen_for_me_comments
                .entry(file_id.to_string())
                .or_default();
            for c in list {
                if !c.deleted && !c.resolved && c.is_for_user(me) {
                    entry.insert(comment_seen_token(c));
                }
            }
        }
    }

    /// Explicitly mark a file as unread (`m`).
    pub fn mark_unread(&mut self, file_id: &str) {
        self.forced_unread.insert(file_id.to_string());
    }

    /// Count open comments `for_you` that have NOT been locally marked seen.
    pub fn unseen_for_you_count(
        &self,
        file_id: &str,
        comments: Option<&[DriveComment]>,
        me: Option<&DriveUser>,
    ) -> usize {
        let Some(list) = comments else {
            return 0;
        };
        let seen = self.seen_for_me_comments.get(file_id);
        list.iter()
            .filter(|c| !c.deleted && !c.resolved && c.is_for_user(me))
            .filter(|c| {
                seen.map(|s| !s.contains(&comment_seen_token(c)))
                    .unwrap_or(true)
            })
            .count()
    }

    /// True if another user modified the file after both Drive's `viewed_by_me_time` AND local `last_viewed`.
    pub fn has_unseen_recent_activity(&self, file: &DriveFile, now: DateTime<Utc>) -> bool {
        let Some(modified) = file.modified_time else {
            return false;
        };
        if now.signed_duration_since(modified).num_seconds() > MAX_ATTENTION_AGE_SECS {
            return false;
        }
        let local_viewed = self.last_viewed.get(&file.id).copied();
        let effective_viewed = match (file.viewed_by_me_time, local_viewed) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let modified_by_other = file
            .last_modifying_user
            .as_ref()
            .map(|u| !u.me)
            .unwrap_or(false);
        match effective_viewed {
            Some(viewed) => modified_by_other && modified > viewed,
            None => modified_by_other || file.shared_with_me_time.is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DriveCapabilities, MIME_GOOGLE_DOC};

    #[test]
    fn snooze_prunes_expired_and_auto_wakes_on_update() {
        let now = Utc::now();
        let mut st = AppState::default();
        st.snooze(
            "active",
            Some(now + Duration::days(3)),
            true,
            Some(now - Duration::hours(2)),
        );
        st.snooze("indef", None, false, Some(now - Duration::hours(2)));
        st.snooze("expired", Some(now - Duration::minutes(1)), true, None);

        assert!(st.is_snoozed("active", now));
        assert!(st.is_snoozed("indef", now));
        assert!(!st.is_snoozed("expired", now));
        assert_eq!(
            st.snooze_entry("indef", now).unwrap().remaining_label(now),
            "∞"
        );

        let updated_active = DriveFile {
            id: "active".into(),
            name: "Spec".into(),
            mime_type: MIME_GOOGLE_DOC.into(),
            kind: FileKind::Doc,
            modified_time: Some(now),
            viewed_by_me_time: None,
            shared_with_me_time: None,
            created_time: None,
            starred: false,
            shared: false,
            owned_by_me: true,
            owners: vec![],
            last_modifying_user: None,
            web_view_link: None,
            parents: vec![],
            capabilities: DriveCapabilities::default(),
        };
        let mut updated_indef = updated_active.clone();
        updated_indef.id = "indef".into();

        assert!(st.auto_wake_updated_files(&[updated_active, updated_indef], now));
        // `active` had wake_on_updates=true -> woken!
        assert!(!st.is_snoozed("active", now));
        // `indef` had wake_on_updates=false -> stays snoozed!
        assert!(st.is_snoozed("indef", now));

        let dir = std::env::temp_dir().join(format!(
            "gdocs-dash-state-test-{}",
            dash_auth::generate_state()
        ));
        let path = dir.join("state.json");
        st.save(&path).unwrap();
        let loaded = AppState::load(&path);
        assert!(loaded.is_snoozed("indef", now));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_snooze_timestamp_deserializes() {
        let future = Utc::now() + Duration::days(2);
        let json = serde_json::json!({
            "snoozed": {
                "doc1": future.to_rfc3339()
            }
        })
        .to_string();
        let st: AppState = serde_json::from_str(&json).unwrap();
        assert!(st.is_snoozed("doc1", Utc::now()));
        assert!(st.snoozed["doc1"].wake_on_updates);
    }
}
