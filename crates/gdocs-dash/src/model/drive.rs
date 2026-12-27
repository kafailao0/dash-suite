//! Google Drive v3 file, user identity, permission, and dashboard triage models.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const MIME_GOOGLE_DOC: &str = "application/vnd.google-apps.document";
pub const MIME_GOOGLE_SHEET: &str = "application/vnd.google-apps.spreadsheet";

/// Supported Google Workspace document kinds in `gdocs-dash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Doc,
    Sheet,
}

impl FileKind {
    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime {
            MIME_GOOGLE_DOC => Some(Self::Doc),
            MIME_GOOGLE_SHEET => Some(Self::Sheet),
            _ => None,
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Doc => MIME_GOOGLE_DOC,
            Self::Sheet => MIME_GOOGLE_SHEET,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Doc => "DOC",
            Self::Sheet => "SHT",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Doc => "Google Doc",
            Self::Sheet => "Google Sheet",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Doc => "󰈙",
            Self::Sheet => "󰈛",
        }
    }

    pub fn default_web_url(self, file_id: &str) -> String {
        match self {
            Self::Doc => format!("https://docs.google.com/document/d/{file_id}/edit"),
            Self::Sheet => format!("https://docs.google.com/spreadsheets/d/{file_id}/edit"),
        }
    }
}

/// Action-first dashboard tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DashboardTab {
    #[default]
    ActionRecent,
    Owned,
    Shared,
    Starred,
}

impl DashboardTab {
    pub const ALL: [DashboardTab; 4] = [
        DashboardTab::ActionRecent,
        DashboardTab::Owned,
        DashboardTab::Shared,
        DashboardTab::Starred,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ActionRecent => "Action & Recent",
            Self::Owned => "Owned",
            Self::Shared => "Shared",
            Self::Starred => "Starred",
        }
    }

    pub fn cache_key(self) -> &'static str {
        match self {
            Self::ActionRecent => "action_recent",
            Self::Owned => "owned",
            Self::Shared => "shared",
            Self::Starred => "starred",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::ActionRecent => 0,
            Self::Owned => 1,
            Self::Shared => 2,
            Self::Starred => 3,
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// File type filter cycled with `T` (`All -> Docs -> Sheets`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TypeFilter {
    #[default]
    All,
    Docs,
    Sheets,
}

impl TypeFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::All => Self::Docs,
            Self::Docs => Self::Sheets,
            Self::Sheets => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Docs => "Docs",
            Self::Sheets => "Sheets",
        }
    }

    pub fn matches(self, kind: FileKind) -> bool {
        match self {
            Self::All => true,
            Self::Docs => kind == FileKind::Doc,
            Self::Sheets => kind == FileKind::Sheet,
        }
    }
}

/// Visual triage sections inside the unified dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TriageGroup {
    NeedsAttention,
    Recent,
    Snoozed,
}

impl TriageGroup {
    pub fn title(self) -> &'static str {
        match self {
            Self::NeedsAttention => "NEEDS ATTENTION",
            Self::Recent => "RECENT",
            Self::Snoozed => "SNOOZED",
        }
    }
}

/// User summary returned by Google Drive API v3 (`owners`, `lastModifyingUser`, `about.user`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DriveUser {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email_address: String,
    #[serde(default)]
    pub permission_id: String,
    #[serde(default)]
    pub me: bool,
}

impl DriveUser {
    pub fn display(&self) -> &str {
        if !self.display_name.is_empty() {
            &self.display_name
        } else if !self.email_address.is_empty() {
            &self.email_address
        } else {
            "Unknown"
        }
    }
}

/// Authenticated account info returned by `drive.about.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DriveAbout {
    pub user: DriveUser,
}

/// File capabilities returned by Drive API v3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DriveCapabilities {
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_comment: bool,
    #[serde(default)]
    pub can_share: bool,
    #[serde(default)]
    pub can_rename: bool,
    #[serde(default)]
    pub can_trash: bool,
}

/// Normalized Google Doc / Google Sheet metadata from Drive API v3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub kind: FileKind,
    #[serde(default)]
    pub modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub viewed_by_me_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub shared_with_me_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub owned_by_me: bool,
    #[serde(default)]
    pub owners: Vec<DriveUser>,
    #[serde(default)]
    pub last_modifying_user: Option<DriveUser>,
    #[serde(default)]
    pub web_view_link: Option<String>,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub capabilities: DriveCapabilities,
}

impl DriveFile {
    pub fn web_url(&self) -> String {
        self.web_view_link
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.kind.default_web_url(&self.id))
    }

    pub fn owner_label(&self) -> &str {
        if self.owned_by_me {
            return "me";
        }
        self.owners
            .first()
            .map(DriveUser::display)
            .unwrap_or("Shared")
    }

    pub fn last_editor_label(&self) -> &str {
        self.last_modifying_user
            .as_ref()
            .map(|u| if u.me { "me" } else { u.display() })
            .unwrap_or_else(|| self.owner_label())
    }

    /// True if another user modified or shared the file after the current user last viewed it.
    pub fn has_unread_activity(&self) -> bool {
        let modified_by_other = self
            .last_modifying_user
            .as_ref()
            .map(|u| !u.me)
            .unwrap_or(false);

        if let Some(modified) = self.modified_time {
            match self.viewed_by_me_time {
                Some(viewed) => modified_by_other && modified > viewed,
                None => modified_by_other || self.shared_with_me_time.is_some(),
            }
        } else {
            false
        }
    }
}

/// Drive API v3 permission entry for Sharing & Permissions modal (`p`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrivePermission {
    pub id: String,
    #[serde(rename = "type")]
    pub perm_type: String,
    pub role: String,
    #[serde(default)]
    pub email_address: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub allow_file_discovery: Option<bool>,
}

impl DrivePermission {
    pub fn is_anyone(&self) -> bool {
        self.perm_type == "anyone"
    }

    pub fn principal_label(&self) -> String {
        if self.perm_type == "anyone" {
            return "Anyone with the link".to_string();
        }
        if self.perm_type == "domain" {
            return format!(
                "Domain: {}",
                self.domain.as_deref().unwrap_or("organization")
            );
        }
        match (&self.display_name, &self.email_address) {
            (Some(name), Some(email)) if !name.is_empty() && name != email => {
                format!("{name} <{email}>")
            }
            (_, Some(email)) if !email.is_empty() => email.clone(),
            (Some(name), _) if !name.is_empty() => name.clone(),
            _ => self.id.clone(),
        }
    }
}

/// Summary of hydrated comment counts for a Drive file on the Dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CommentSummary {
    pub open_count: usize,
    pub resolved_count: usize,
    pub for_you_count: usize,
}

/// Format a timestamp as a concise relative string (e.g., `4m`, `2h`, `3d`, `Dec 18`).
pub fn format_relative_time(ts: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(ts) = ts else {
        return "-".to_string();
    };
    let diff = now.signed_duration_since(ts);
    if diff.num_seconds() < 60 {
        "now".to_string()
    } else if diff.num_minutes() < 60 {
        format!("{}m", diff.num_minutes())
    } else if diff.num_hours() < 24 {
        format!("{}h", diff.num_hours())
    } else if diff.num_days() < 14 {
        format!("{}d", diff.num_days())
    } else if diff.num_days() < 300 {
        ts.format("%b %d").to_string()
    } else {
        ts.format("%Y-%m-%d").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn type_filter_cycles_cleanly() {
        let f = TypeFilter::All;
        assert_eq!(f.cycle(), TypeFilter::Docs);
        assert_eq!(f.cycle().cycle(), TypeFilter::Sheets);
        assert_eq!(f.cycle().cycle().cycle(), TypeFilter::All);
    }

    #[test]
    fn unread_activity_detects_other_user_edits_after_view() {
        let now = Utc::now();
        let file = DriveFile {
            id: "1".into(),
            name: "Spec".into(),
            mime_type: MIME_GOOGLE_DOC.into(),
            kind: FileKind::Doc,
            modified_time: Some(now),
            viewed_by_me_time: Some(now - Duration::hours(2)),
            shared_with_me_time: None,
            created_time: None,
            starred: false,
            shared: true,
            owned_by_me: true,
            owners: vec![],
            last_modifying_user: Some(DriveUser {
                display_name: "Alice".into(),
                email_address: "alice@example.com".into(),
                permission_id: "p1".into(),
                me: false,
            }),
            web_view_link: None,
            parents: vec![],
            capabilities: DriveCapabilities::default(),
        };
        assert!(file.has_unread_activity());
    }

    #[test]
    fn relative_time_formatting() {
        let now = Utc::now();
        assert_eq!(
            format_relative_time(Some(now - Duration::seconds(15)), now),
            "now"
        );
        assert_eq!(
            format_relative_time(Some(now - Duration::minutes(12)), now),
            "12m"
        );
        assert_eq!(
            format_relative_time(Some(now - Duration::hours(5)), now),
            "5h"
        );
        assert_eq!(
            format_relative_time(Some(now - Duration::days(3)), now),
            "3d"
        );
    }
}
