//! Google Drive API v3 Comments & Replies models + `For you` / anchoring helpers.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::model::DriveUser;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CommentAuthor {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email_address: String,
    #[serde(default)]
    pub me: bool,
}

impl CommentAuthor {
    pub fn display(&self) -> &str {
        if self.me {
            "You"
        } else if !self.display_name.is_empty() {
            &self.display_name
        } else if !self.email_address.is_empty() {
            &self.email_address
        } else {
            "Unknown"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuotedFileContent {
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveReply {
    pub id: String,
    #[serde(default)]
    pub author: CommentAuthor,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveComment {
    pub id: String,
    #[serde(default)]
    pub author: CommentAuthor,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub quoted_file_content: Option<QuotedFileContent>,
    #[serde(default)]
    pub replies: Vec<DriveReply>,
}

impl DriveComment {
    /// Clean quoted text for matching against document prose or cell values.
    pub fn quoted_text(&self) -> Option<&str> {
        self.quoted_file_content
            .as_ref()
            .map(|q| q.value.trim())
            .filter(|s| !s.is_empty())
    }

    /// Most recent activity timestamp across the comment and its non-deleted replies.
    pub fn latest_activity(&self) -> Option<DateTime<Utc>> {
        let mut best = self.modified_time.or(self.created_time);
        for reply in &self.replies {
            if reply.deleted {
                continue;
            }
            let ts = reply.modified_time.or(reply.created_time);
            if ts > best {
                best = ts;
            }
        }
        best
    }

    /// Determine whether this comment thread is relevant "For you" using current user identity:
    /// - Explicitly `@`-mentions your email or display name in comment or any reply
    /// - You authored the comment or participated in the replies
    pub fn is_for_user(&self, me: Option<&DriveUser>) -> bool {
        if self.author.me || self.replies.iter().any(|r| !r.deleted && r.author.me) {
            return true;
        }
        let Some(me) = me else {
            return false;
        };

        let email_lower = me.email_address.trim().to_ascii_lowercase();
        let name_lower = me.display_name.trim().to_ascii_lowercase();
        let handle_lower = email_lower
            .split('@')
            .next()
            .unwrap_or_default()
            .to_string();

        let matches_text = |text: &str| -> bool {
            let lower = text.to_ascii_lowercase();
            if !email_lower.is_empty()
                && (lower.contains(&format!("@{email_lower}"))
                    || lower.contains(&format!("+{email_lower}")))
            {
                return true;
            }
            if !name_lower.is_empty()
                && (lower.contains(&format!("@{name_lower}"))
                    || lower.contains(&format!("+{name_lower}")))
            {
                return true;
            }
            if handle_lower.len() >= 3
                && (lower.contains(&format!("@{handle_lower}"))
                    || lower.contains(&format!("+{handle_lower}")))
            {
                return true;
            }
            false
        };

        if matches_text(&self.content) {
            return true;
        }
        self.replies
            .iter()
            .any(|r| !r.deleted && matches_text(&r.content))
    }
}

/// Base visibility mode for the `C` Comment Filter & Sort Modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommentBaseFilter {
    #[default]
    OpenOnly,
    OpenAndResolved,
    Hidden,
}

impl CommentBaseFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenOnly => "Open",
            Self::OpenAndResolved => "Open+Resolved",
            Self::Hidden => "Hidden",
        }
    }
}

/// Orthogonal comment filter & sort state for `DocPage` (`C` modal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentFilterConfig {
    pub base: CommentBaseFilter,
    pub for_you_only: bool,
    pub all_tabs: bool,
    pub hide_suggested_edits: bool,
    pub sort: CommentSort,
}

impl Default for CommentFilterConfig {
    fn default() -> Self {
        Self {
            base: CommentBaseFilter::OpenOnly,
            for_you_only: false,
            all_tabs: false,
            hide_suggested_edits: false,
            sort: CommentSort::Newest,
        }
    }
}

impl CommentFilterConfig {
    pub fn summary_label(self) -> String {
        let mut parts = vec![self.base.label().to_string()];
        if self.for_you_only {
            parts.push("For you".to_string());
        }
        if self.all_tabs {
            parts.push("All tabs".to_string());
        }
        parts.join(" · ")
    }
}

/// Filter modes for the Comments sidebar (legacy simple cycle used by `SheetPage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommentFilter {
    #[default]
    Open,
    OpenAndResolved,
    Hidden,
    ForYou,
}

impl CommentFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::Open => Self::OpenAndResolved,
            Self::OpenAndResolved => Self::ForYou,
            Self::ForYou => Self::Hidden,
            Self::Hidden => Self::Open,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::OpenAndResolved => "Open+Resolved",
            Self::ForYou => "For you",
            Self::Hidden => "Hidden",
        }
    }
}

/// Sort modes for the Comments sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommentSort {
    #[default]
    DocumentOrder,
    Newest,
}

impl CommentSort {
    pub fn toggle(self) -> Self {
        match self {
            Self::DocumentOrder => Self::Newest,
            Self::Newest => Self::DocumentOrder,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DocumentOrder => "Doc order",
            Self::Newest => "Newest",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_you_matches_mentions_and_participation() {
        let me = DriveUser {
            display_name: "Alex Rivera".into(),
            email_address: "alex.rivera@acme.dev".into(),
            permission_id: "p1".into(),
            me: true,
        };

        let mentioned = DriveComment {
            id: "c1".into(),
            author: CommentAuthor {
                display_name: "Sam".into(),
                email_address: "sam@acme.dev".into(),
                me: false,
            },
            content: "Can @alex.rivera@acme.dev double-check Q3 targets?".into(),
            created_time: None,
            modified_time: None,
            resolved: false,
            deleted: false,
            anchor: None,
            quoted_file_content: None,
            replies: vec![],
        };
        assert!(mentioned.is_for_user(Some(&me)));

        let unrelated = DriveComment {
            id: "c2".into(),
            author: CommentAuthor {
                display_name: "Sam".into(),
                email_address: "sam@acme.dev".into(),
                me: false,
            },
            content: "Looks good to me.".into(),
            created_time: None,
            modified_time: None,
            resolved: false,
            deleted: false,
            anchor: None,
            quoted_file_content: None,
            replies: vec![],
        };
        assert!(!unrelated.is_for_user(Some(&me)));
    }
}
