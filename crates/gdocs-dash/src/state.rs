//! Local persistent UI state saved to `$XDG_DATA_HOME/gdocs-dash/state.json`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::model::{DashboardTab, TypeFilter};

/// Snooze duration presets in the Dashboard snooze modal (`z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozePreset {
    OneHour,
    TomorrowMorning,
    NextWeek,
}

impl SnoozePreset {
    pub const ALL: [SnoozePreset; 3] = [
        SnoozePreset::OneHour,
        SnoozePreset::TomorrowMorning,
        SnoozePreset::NextWeek,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::OneHour => "1 hour",
            Self::TomorrowMorning => "Tomorrow 9:00 AM",
            Self::NextWeek => "Next week (7 days)",
        }
    }

    pub fn wake_time(self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::OneHour => now + Duration::hours(1),
            Self::TomorrowMorning => {
                let local_now = now.with_timezone(&Local);
                let tomorrow = local_now.date_naive() + Duration::days(1);
                let nine_am = NaiveTime::from_hms_opt(9, 0, 0).unwrap();
                let naive_dt = tomorrow.and_time(nine_am);
                Local
                    .from_local_datetime(&naive_dt)
                    .earliest()
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|| now + Duration::hours(18))
            }
            Self::NextWeek => now + Duration::days(7),
        }
    }
}

/// Persistent per-sheet viewport cursor memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SheetCursorMemory {
    pub sheet_id: i64,
    pub row: usize,
    pub col: usize,
}

/// Persistent UI & local triage state across restarts.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppState {
    #[serde(default)]
    pub active_tab: DashboardTab,
    #[serde(default)]
    pub type_filter: TypeFilter,
    /// Map of `file_id -> wake_at` for locally snoozed files.
    #[serde(default)]
    pub snoozed: HashMap<String, DateTime<Utc>>,
    /// Recently opened file IDs (most recent first).
    #[serde(default)]
    pub recent_opened: Vec<String>,
    /// Last cursor line per Google Doc ID.
    #[serde(default)]
    pub doc_cursors: HashMap<String, usize>,
    /// Last active tab & cell per Google Sheet ID.
    #[serde(default)]
    pub sheet_cursors: HashMap<String, SheetCursorMemory>,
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
        self.snoozed.retain(|_, wake| *wake > now);
        self.snoozed.len() != before
    }

    pub fn is_snoozed(&self, file_id: &str, now: DateTime<Utc>) -> bool {
        self.snoozed
            .get(file_id)
            .map(|wake| *wake > now)
            .unwrap_or(false)
    }

    pub fn snooze_until(&self, file_id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.snoozed
            .get(file_id)
            .copied()
            .filter(|wake| *wake > now)
    }

    pub fn snooze(&mut self, file_id: impl Into<String>, wake_at: DateTime<Utc>) {
        self.snoozed.insert(file_id.into(), wake_at);
    }

    pub fn unsnooze(&mut self, file_id: &str) -> bool {
        self.snoozed.remove(file_id).is_some()
    }

    pub fn record_opened(&mut self, file_id: &str) {
        self.recent_opened.retain(|id| id != file_id);
        self.recent_opened.insert(0, file_id.to_string());
        self.recent_opened.truncate(50);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snooze_prunes_expired_and_roundtrips() {
        let now = Utc::now();
        let mut st = AppState::default();
        st.snooze("active", now + Duration::hours(2));
        st.snooze("expired", now - Duration::minutes(1));

        assert!(st.is_snoozed("active", now));
        assert!(!st.is_snoozed("expired", now));
        assert!(st.prune_expired_snoozes(now));
        assert_eq!(st.snoozed.len(), 1);

        let dir = std::env::temp_dir().join(format!(
            "gdocs-dash-state-test-{}",
            dash_auth::generate_state()
        ));
        let path = dir.join("state.json");
        st.save(&path).unwrap();
        let loaded = AppState::load(&path);
        assert!(loaded.is_snoozed("active", now));
        let _ = fs::remove_dir_all(&dir);
    }
}
