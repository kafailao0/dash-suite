use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use dash_ui::theme::{
    MOCHA_BLUE, MOCHA_GREEN, MOCHA_MAUVE, MOCHA_OVERLAY1, MOCHA_PEACH, MOCHA_PINK, MOCHA_RED,
    MOCHA_ROSEWATER, MOCHA_SKY, MOCHA_SURFACE2, MOCHA_TEAL, MOCHA_YELLOW,
};
use ratatui::style::Color;
use serde::{Deserialize, Serialize};

/// Whether a note is a free-form Markdown note or an ordered checklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    #[default]
    Note,
    Checklist,
}

impl NoteKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Checklist => "checklist",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Checklist => "Checklist",
        }
    }
}

impl fmt::Display for NoteKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NoteKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "note" | "text" => Ok(Self::Note),
            "checklist" | "list" => Ok(Self::Checklist),
            other => Err(format!("unknown note kind: {other}")),
        }
    }
}

/// Note accent color mapped to Catppuccin Mocha palette constants so `dash-ui`'s
/// `remap_buffer_to_latte` automatically adapts note accents in Light mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoteColor {
    #[default]
    #[serde(alias = "none")]
    Default,
    #[serde(alias = "red")]
    Coral,
    Peach,
    Yellow,
    Green,
    Teal,
    Sky,
    Blue,
    Mauve,
    Pink,
    Rosewater,
    #[serde(alias = "grey")]
    Gray,
}

impl NoteColor {
    /// All supported note colors in palette display order.
    pub const fn all() -> &'static [NoteColor] {
        &[
            Self::Default,
            Self::Coral,
            Self::Peach,
            Self::Yellow,
            Self::Green,
            Self::Teal,
            Self::Sky,
            Self::Blue,
            Self::Mauve,
            Self::Pink,
            Self::Rosewater,
            Self::Gray,
        ]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Coral => "coral",
            Self::Peach => "peach",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Teal => "teal",
            Self::Sky => "sky",
            Self::Blue => "blue",
            Self::Mauve => "mauve",
            Self::Pink => "pink",
            Self::Rosewater => "rosewater",
            Self::Gray => "gray",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Coral => "Coral",
            Self::Peach => "Peach",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Teal => "Teal",
            Self::Sky => "Sky",
            Self::Blue => "Blue",
            Self::Mauve => "Mauve",
            Self::Pink => "Pink",
            Self::Rosewater => "Rosewater",
            Self::Gray => "Gray",
        }
    }

    /// Catppuccin Mocha RGB color for this note color.
    ///
    /// Reuses `dash_ui::theme::MOCHA_*` constants so `remap_buffer_to_latte`
    /// remaps every note color automatically in Light mode.
    pub const fn mocha_rgb(self) -> Color {
        match self {
            Self::Default => MOCHA_SURFACE2,
            Self::Coral => MOCHA_RED,
            Self::Peach => MOCHA_PEACH,
            Self::Yellow => MOCHA_YELLOW,
            Self::Green => MOCHA_GREEN,
            Self::Teal => MOCHA_TEAL,
            Self::Sky => MOCHA_SKY,
            Self::Blue => MOCHA_BLUE,
            Self::Mauve => MOCHA_MAUVE,
            Self::Pink => MOCHA_PINK,
            Self::Rosewater => MOCHA_ROSEWATER,
            Self::Gray => MOCHA_OVERLAY1,
        }
    }

    /// Optional accent color (`None` for [`NoteColor::Default`], `Some(MOCHA_*)` otherwise).
    pub const fn accent_color(self) -> Option<Color> {
        match self {
            Self::Default => None,
            other => Some(other.mocha_rgb()),
        }
    }

    /// Parse a color string, falling back to [`NoteColor::Default`] if unrecognized.
    pub fn from_str_lossy(s: &str) -> Self {
        s.parse().unwrap_or(Self::Default)
    }
}

impl fmt::Display for NoteColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NoteColor {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "none" => Ok(Self::Default),
            "coral" | "red" => Ok(Self::Coral),
            "peach" | "orange" => Ok(Self::Peach),
            "yellow" => Ok(Self::Yellow),
            "green" => Ok(Self::Green),
            "teal" => Ok(Self::Teal),
            "sky" | "cyan" => Ok(Self::Sky),
            "blue" => Ok(Self::Blue),
            "mauve" | "purple" => Ok(Self::Mauve),
            "pink" => Ok(Self::Pink),
            "rosewater" | "brown" => Ok(Self::Rosewater),
            "gray" | "grey" => Ok(Self::Gray),
            other => Err(format!("unknown note color: {other}")),
        }
    }
}

/// A single item inside a checklist note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecklistItem {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub checked: bool,
}

/// Metadata for an attachment (image, drawing, audio, or file) on a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub id: String,
    #[serde(default)]
    pub mime_type: String,
    /// Kind classification: `"image"`, `"drawing"`, `"audio"`, or `"file"`.
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Core note / checklist record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: NoteKind,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub items: Vec<ChecklistItem>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub trashed: bool,
    #[serde(default)]
    pub color: NoteColor,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Note {
    /// Whether this note is neither archived nor trashed.
    pub fn is_active(&self) -> bool {
        !self.archived && !self.trashed
    }

    /// Number of unchecked checklist items (0 for non-checklist notes).
    pub fn unchecked_count(&self) -> usize {
        if self.kind != NoteKind::Checklist {
            return 0;
        }
        self.items.iter().filter(|item| !item.checked).count()
    }

    /// Number of checked checklist items (0 for non-checklist notes).
    pub fn checked_count(&self) -> usize {
        if self.kind != NoteKind::Checklist {
            return 0;
        }
        self.items.iter().filter(|item| item.checked).count()
    }

    /// Indices into `self.items` in display order: unchecked items first (preserving
    /// relative order), followed by checked items (preserving relative order) only
    /// when `!hide_completed`. Returns an empty `Vec` for non-checklist notes.
    pub fn visible_item_indices(&self, hide_completed: bool) -> Vec<usize> {
        if self.kind != NoteKind::Checklist {
            return Vec::new();
        }
        let mut indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.checked)
            .map(|(idx, _)| idx)
            .collect();
        if !hide_completed {
            indices.extend(
                self.items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.checked)
                    .map(|(idx, _)| idx),
            );
        }
        indices
    }

    /// Checklist items in unchecked-first display order (preserving relative order
    /// within unchecked and checked groups). Returns an empty `Vec` for non-checklist notes.
    pub fn ordered_items(&self) -> Vec<&ChecklistItem> {
        self.visible_item_indices(false)
            .into_iter()
            .map(|idx| &self.items[idx])
            .collect()
    }

    /// Case-insensitive multi-term substring match across title, body, items, and labels.
    pub fn matches_query(&self, query: &str) -> bool {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        if terms.is_empty() {
            return true;
        }

        let title_l = self.title.to_ascii_lowercase();
        let body_l = self.body.to_ascii_lowercase();
        let items_l: Vec<String> = self
            .items
            .iter()
            .map(|it| it.text.to_ascii_lowercase())
            .collect();
        let labels_l: Vec<String> = self
            .labels
            .iter()
            .map(|lb| lb.to_ascii_lowercase())
            .collect();

        terms.iter().all(|term| {
            title_l.contains(term)
                || body_l.contains(term)
                || items_l.iter().any(|it| it.contains(term))
                || labels_l.iter().any(|lb| lb.contains(term))
        })
    }
}

/// Top-level navigation tabs in `keep-dash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoteTab {
    #[default]
    All,
    Pinned,
    Lists,
    Archive,
    Trash,
}

impl NoteTab {
    pub const fn all() -> &'static [NoteTab] {
        &[
            Self::All,
            Self::Pinned,
            Self::Lists,
            Self::Archive,
            Self::Trash,
        ]
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pinned => "Pinned",
            Self::Lists => "Lists",
            Self::Archive => "Archive",
            Self::Trash => "Trash",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Pinned => 1,
            Self::Lists => 2,
            Self::Archive => 3,
            Self::Trash => 4,
        }
    }

    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::All,
            1 => Self::Pinned,
            2 => Self::Lists,
            3 => Self::Archive,
            4 => Self::Trash,
            _ => Self::All,
        }
    }

    pub const fn next(self) -> Self {
        let tabs = Self::all();
        tabs[(self.index() + 1) % tabs.len()]
    }

    pub const fn prev(self) -> Self {
        let tabs = Self::all();
        tabs[(self.index() + tabs.len() - 1) % tabs.len()]
    }
}

/// Pure filtering and sorting helper for displaying notes under a tab, optional
/// color filter, and optional text query.
///
/// Tab membership:
/// - `All`: `!archived && !trashed` (pinned notes first, then newest `updated_at` first)
/// - `Pinned`: `pinned && !archived && !trashed` (newest `updated_at` first)
/// - `Lists`: `kind == Checklist && !archived && !trashed` (newest `updated_at` first)
/// - `Archive`: `archived && !trashed` (newest `updated_at` first)
/// - `Trash`: `trashed` (newest `updated_at` first)
pub fn filter_and_sort_notes<'a>(
    notes: &'a [Note],
    tab: NoteTab,
    color_filter: Option<NoteColor>,
    query: &str,
) -> Vec<&'a Note> {
    let mut filtered: Vec<&'a Note> = notes
        .iter()
        .filter(|note| match tab {
            NoteTab::All => !note.archived && !note.trashed,
            NoteTab::Pinned => note.pinned && !note.archived && !note.trashed,
            NoteTab::Lists => note.kind == NoteKind::Checklist && !note.archived && !note.trashed,
            NoteTab::Archive => note.archived && !note.trashed,
            NoteTab::Trash => note.trashed,
        })
        .filter(|note| match color_filter {
            Some(c) => note.color == c,
            None => true,
        })
        .filter(|note| note.matches_query(query))
        .collect();

    filtered.sort_by(|a, b| {
        if tab == NoteTab::All {
            let pin_ord = b.pinned.cmp(&a.pinned);
            if pin_ord != Ordering::Equal {
                return pin_ord;
            }
        }
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    filtered
}

/// Count total unchecked checklist items across active (non-archived, non-trashed)
/// pinned checklists, used for the OSC 1337 tab badge.
pub fn pinned_unchecked_count(notes: &[Note]) -> usize {
    notes
        .iter()
        .filter(|note| note.pinned && note.is_active() && note.kind == NoteKind::Checklist)
        .map(Note::unchecked_count)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use dash_ui::theme::{mocha_to_latte, LATTE_RED};

    fn make_note(id: &str, title: &str, offset_secs: i64) -> Note {
        let ts = DateTime::from_timestamp(1_700_000_000 + offset_secs, 0).unwrap();
        Note {
            id: id.to_string(),
            title: title.to_string(),
            kind: NoteKind::Note,
            body: String::new(),
            items: Vec::new(),
            pinned: false,
            archived: false,
            trashed: false,
            color: NoteColor::Default,
            labels: Vec::new(),
            attachments: Vec::new(),
            created_at: ts,
            updated_at: ts,
        }
    }

    #[test]
    fn attachment_info_deserializes_present_and_omitted_backward_compatibly() {
        let without_attachments = r#"{
            "id": "n1",
            "title": "Legacy",
            "kind": "note",
            "body": "Hello",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }"#;
        let legacy: Note = serde_json::from_str(without_attachments).unwrap();
        assert!(legacy.attachments.is_empty());

        let with_attachments = r#"{
            "id": "n2",
            "title": "Media",
            "kind": "note",
            "body": "",
            "attachments": [
                {"id": "b1", "mime_type": "image/png", "kind": "image", "title": "receipt.png"},
                {"id": "b2", "mime_type": "audio/3gpp", "kind": "audio"}
            ],
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }"#;
        let media: Note = serde_json::from_str(with_attachments).unwrap();
        assert_eq!(media.attachments.len(), 2);
        assert_eq!(
            media.attachments[0],
            AttachmentInfo {
                id: "b1".into(),
                mime_type: "image/png".into(),
                kind: "image".into(),
                title: Some("receipt.png".into()),
            }
        );
        assert_eq!(
            media.attachments[1],
            AttachmentInfo {
                id: "b2".into(),
                mime_type: "audio/3gpp".into(),
                kind: "audio".into(),
                title: None,
            }
        );
    }

    #[test]
    fn note_color_parsing_and_latte_remapping() {
        assert_eq!("red".parse::<NoteColor>().unwrap(), NoteColor::Coral);
        assert_eq!("CORAL".parse::<NoteColor>().unwrap(), NoteColor::Coral);
        assert_eq!("grey".parse::<NoteColor>().unwrap(), NoteColor::Gray);
        assert_eq!(NoteColor::all().len(), 12);

        for &color in NoteColor::all() {
            assert_eq!(color.as_str().parse::<NoteColor>().unwrap(), color);
            // Every Mocha color constant must remap to a distinct Latte color
            assert_ne!(mocha_to_latte(color.mocha_rgb()), color.mocha_rgb());
        }
        assert_eq!(mocha_to_latte(NoteColor::Coral.mocha_rgb()), LATTE_RED);
        assert!(NoteColor::Default.accent_color().is_none());
        assert_eq!(NoteColor::Coral.accent_color(), Some(MOCHA_RED));

        // Serde alias "red" -> Coral
        let parsed: NoteColor = serde_json::from_str("\"red\"").unwrap();
        assert_eq!(parsed, NoteColor::Coral);
    }

    #[test]
    fn filter_and_sort_notes_respects_tabs_pinning_color_and_query() {
        let mut n_old_pinned = make_note("n1", "Pinned Idea", 10);
        n_old_pinned.pinned = true;
        n_old_pinned.color = NoteColor::Yellow;
        n_old_pinned.labels = vec!["work".to_string()];

        let mut n_new = make_note("n2", "Fresh Note", 300);
        n_new.body = "Discuss roadmap details".to_string();
        n_new.color = NoteColor::Blue;

        let mut n_list = make_note("n3", "Groceries", 200);
        n_list.kind = NoteKind::Checklist;
        n_list.color = NoteColor::Yellow;
        n_list.items = vec![
            ChecklistItem {
                id: "i1".to_string(),
                text: "Oat milk".to_string(),
                checked: false,
            },
            ChecklistItem {
                id: "i2".to_string(),
                text: "Bread".to_string(),
                checked: true,
            },
        ];

        let mut n_archived = make_note("n4", "Archived", 400);
        n_archived.archived = true;
        n_archived.pinned = true;

        let mut n_trashed = make_note("n5", "Trashed", 500);
        n_trashed.trashed = true;
        n_trashed.archived = true; // trashed takes precedence over archive

        let notes = vec![n_old_pinned, n_new, n_list, n_archived, n_trashed];

        // All: pinned first even if older, excludes archived & trashed
        let all = filter_and_sort_notes(&notes, NoteTab::All, None, "");
        let all_ids: Vec<&str> = all.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(all_ids, vec!["n1", "n2", "n3"]);

        // Pinned: only active pinned notes
        let pinned = filter_and_sort_notes(&notes, NoteTab::Pinned, None, "");
        assert_eq!(
            pinned.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n1"]
        );

        // Lists: only active checklists
        let lists = filter_and_sort_notes(&notes, NoteTab::Lists, None, "");
        assert_eq!(
            lists.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n3"]
        );

        // Archive: archived & !trashed
        let archive = filter_and_sort_notes(&notes, NoteTab::Archive, None, "");
        assert_eq!(
            archive.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n4"]
        );

        // Trash: trashed (even if archived was also set)
        let trash = filter_and_sort_notes(&notes, NoteTab::Trash, None, "");
        assert_eq!(
            trash.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n5"]
        );

        // Color filter + query matching checklist item text
        let yellow = filter_and_sort_notes(&notes, NoteTab::All, Some(NoteColor::Yellow), "");
        assert_eq!(
            yellow.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n1", "n3"]
        );

        let milk = filter_and_sort_notes(&notes, NoteTab::All, Some(NoteColor::Yellow), "oat milk");
        assert_eq!(
            milk.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n3"]
        );

        // Label query
        let work = filter_and_sort_notes(&notes, NoteTab::All, None, "WORK");
        assert_eq!(
            work.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["n1"]
        );
    }

    #[test]
    fn pinned_unchecked_count_ignores_unpinned_archived_trashed_and_plain_notes() {
        let mut active_pinned_list = make_note("p1", "Today", 10);
        active_pinned_list.kind = NoteKind::Checklist;
        active_pinned_list.pinned = true;
        active_pinned_list.items = vec![
            ChecklistItem {
                id: "1".into(),
                text: "One".into(),
                checked: false,
            },
            ChecklistItem {
                id: "2".into(),
                text: "Two".into(),
                checked: true,
            },
            ChecklistItem {
                id: "3".into(),
                text: "Three".into(),
                checked: false,
            },
        ];

        let mut second_pinned_list = make_note("p2", "Week", 20);
        second_pinned_list.kind = NoteKind::Checklist;
        second_pinned_list.pinned = true;
        second_pinned_list.updated_at += Duration::seconds(5);
        second_pinned_list.items = vec![ChecklistItem {
            id: "4".into(),
            text: "Four".into(),
            checked: false,
        }];

        let mut unpinned_list = make_note("u1", "Later", 30);
        unpinned_list.kind = NoteKind::Checklist;
        unpinned_list.items = vec![ChecklistItem {
            id: "5".into(),
            text: "Ignored".into(),
            checked: false,
        }];

        let mut archived_pinned = active_pinned_list.clone();
        archived_pinned.id = "a1".into();
        archived_pinned.archived = true;

        let mut trashed_pinned = active_pinned_list.clone();
        trashed_pinned.id = "t1".into();
        trashed_pinned.trashed = true;

        let mut pinned_plain = make_note("n1", "Plain", 40);
        pinned_plain.pinned = true;
        pinned_plain.items = vec![ChecklistItem {
            id: "6".into(),
            text: "Not a checklist".into(),
            checked: false,
        }];

        let notes = vec![
            active_pinned_list,
            second_pinned_list,
            unpinned_list,
            archived_pinned,
            trashed_pinned,
            pinned_plain,
        ];
        assert_eq!(pinned_unchecked_count(&notes), 3);
    }

    #[test]
    fn visible_item_indices_and_ordered_items_put_unchecked_first() {
        let mut list = make_note("l1", "Shopping", 10);
        list.kind = NoteKind::Checklist;
        list.items = vec![
            ChecklistItem {
                id: "c0".into(),
                text: "Done A".into(),
                checked: true,
            },
            ChecklistItem {
                id: "u1".into(),
                text: "Todo A".into(),
                checked: false,
            },
            ChecklistItem {
                id: "c2".into(),
                text: "Done B".into(),
                checked: true,
            },
            ChecklistItem {
                id: "u3".into(),
                text: "Todo B".into(),
                checked: false,
            },
        ];

        assert_eq!(list.visible_item_indices(true), vec![1, 3]);
        assert_eq!(list.visible_item_indices(false), vec![1, 3, 0, 2]);
        let ordered_ids: Vec<&str> = list
            .ordered_items()
            .iter()
            .map(|it| it.id.as_str())
            .collect();
        assert_eq!(ordered_ids, vec!["u1", "u3", "c0", "c2"]);

        let mut plain = make_note("n1", "Plain", 20);
        plain.items = list.items.clone();
        assert!(plain.visible_item_indices(false).is_empty());
        assert!(plain.ordered_items().is_empty());
    }

    #[test]
    fn note_tab_helpers_are_consistent() {
        for (i, &tab) in NoteTab::all().iter().enumerate() {
            assert_eq!(tab.index(), i);
            assert_eq!(NoteTab::from_index(i), tab);
            assert!(!tab.label().is_empty());
        }
        assert_eq!(NoteTab::All.prev(), NoteTab::Trash);
        assert_eq!(NoteTab::Trash.next(), NoteTab::All);
    }
}
