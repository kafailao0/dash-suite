//! Core Google Drive domain types, virtual roots, icons, sorting, and export helpers.

use std::cmp::Ordering;

use chrono::{DateTime, Utc};
use dash_ui::theme;
use ratatui::style::Color;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::config::IconStyle;

pub const MIME_FOLDER: &str = "application/vnd.google-apps.folder";
pub const MIME_SHORTCUT: &str = "application/vnd.google-apps.shortcut";
pub const MIME_DOC: &str = "application/vnd.google-apps.document";
pub const MIME_SHEET: &str = "application/vnd.google-apps.spreadsheet";
pub const MIME_SLIDE: &str = "application/vnd.google-apps.presentation";
pub const MIME_DRAWING: &str = "application/vnd.google-apps.drawing";
pub const MIME_FORM: &str = "application/vnd.google-apps.form";

pub const ROOT_MY_DRIVE_ID: &str = "root";
pub const ROOT_SHARED_WITH_ME_ID: &str = "__shared_with_me__";
pub const ROOT_SHARED_DRIVES_ID: &str = "__shared_drives__";
pub const ROOT_STARRED_ID: &str = "__starred__";
pub const ROOT_RECENT_ID: &str = "__recent__";
pub const ROOT_TRASH_ID: &str = "__trash__";
pub const SEARCH_RESULTS_ID: &str = "__search_results__";

/// Persistent top-level Google Drive roots shown as tabs and accessible via `1`-`6` or `g`-chords.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DriveRoot {
    #[default]
    MyDrive,
    SharedWithMe,
    SharedDrives,
    Starred,
    Recent,
    Trash,
}

impl DriveRoot {
    pub const ALL: [DriveRoot; 6] = [
        DriveRoot::MyDrive,
        DriveRoot::SharedWithMe,
        DriveRoot::SharedDrives,
        DriveRoot::Starred,
        DriveRoot::Recent,
        DriveRoot::Trash,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::MyDrive => 0,
            Self::SharedWithMe => 1,
            Self::SharedDrives => 2,
            Self::Starred => 3,
            Self::Recent => 4,
            Self::Trash => 5,
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Self::MyDrive)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MyDrive => "My Drive",
            Self::SharedWithMe => "Shared",
            Self::SharedDrives => "Drives",
            Self::Starred => "Starred",
            Self::Recent => "Recent",
            Self::Trash => "Trash",
        }
    }

    pub fn full_label(self) -> &'static str {
        match self {
            Self::MyDrive => "My Drive",
            Self::SharedWithMe => "Shared with me",
            Self::SharedDrives => "Shared Drives",
            Self::Starred => "Starred",
            Self::Recent => "Recent",
            Self::Trash => "Trash",
        }
    }

    pub fn virtual_id(self) -> &'static str {
        match self {
            Self::MyDrive => ROOT_MY_DRIVE_ID,
            Self::SharedWithMe => ROOT_SHARED_WITH_ME_ID,
            Self::SharedDrives => ROOT_SHARED_DRIVES_ID,
            Self::Starred => ROOT_STARRED_ID,
            Self::Recent => ROOT_RECENT_ID,
            Self::Trash => ROOT_TRASH_ID,
        }
    }

    pub fn g_chord_char(self) -> char {
        match self {
            Self::MyDrive => 'm',
            Self::SharedWithMe => 's',
            Self::SharedDrives => 'd',
            Self::Starred => '*',
            Self::Recent => 'r',
            Self::Trash => 't',
        }
    }

    pub fn from_g_chord(ch: char) -> Option<Self> {
        match ch {
            'm' => Some(Self::MyDrive),
            's' => Some(Self::SharedWithMe),
            'd' => Some(Self::SharedDrives),
            '*' => Some(Self::Starred),
            'r' => Some(Self::Recent),
            't' => Some(Self::Trash),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        Self::from_index((self.index() + 1) % Self::ALL.len())
    }

    pub fn prev(self) -> Self {
        Self::from_index((self.index() + Self::ALL.len() - 1) % Self::ALL.len())
    }
}

/// Owner summary on a Google Drive item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DriveOwner {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email_address: String,
    #[serde(default)]
    pub me: bool,
}

/// Target details when an item is a Google Drive shortcut.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ShortcutDetails {
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub target_mime_type: String,
}

/// Permission capabilities on a Google Drive item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DriveCapabilities {
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_delete: bool,
    #[serde(default)]
    pub can_trash: bool,
    #[serde(default)]
    pub can_rename: bool,
    #[serde(default)]
    pub can_share: bool,
    #[serde(default)]
    pub can_download: bool,
    #[serde(default)]
    pub can_add_children: bool,
}

/// A file, folder, or shared drive entry in Google Drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DriveItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub trashed: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub owners: Vec<DriveOwner>,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub web_view_link: Option<String>,
    #[serde(default)]
    pub thumbnail_link: Option<String>,
    #[serde(default)]
    pub has_thumbnail: bool,
    #[serde(default)]
    pub md5_checksum: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub drive_id: Option<String>,
    #[serde(default)]
    pub is_shared_drive: bool,
    #[serde(default)]
    pub shortcut_details: Option<ShortcutDetails>,
    #[serde(default)]
    pub capabilities: DriveCapabilities,
}

/// An export format option for Google Workspace files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOption {
    pub label: &'static str,
    pub ext: &'static str,
    pub mime_type: &'static str,
}

impl DriveItem {
    pub fn effective_id(&self) -> &str {
        if self.mime_type == MIME_SHORTCUT {
            if let Some(ref sc) = self.shortcut_details {
                if !sc.target_id.is_empty() {
                    return &sc.target_id;
                }
            }
        }
        &self.id
    }

    pub fn effective_mime(&self) -> &str {
        if self.mime_type == MIME_SHORTCUT {
            if let Some(ref sc) = self.shortcut_details {
                if !sc.target_mime_type.is_empty() {
                    return &sc.target_mime_type;
                }
            }
        }
        &self.mime_type
    }

    pub fn is_folder(&self) -> bool {
        self.is_shared_drive || self.effective_mime() == MIME_FOLDER
    }

    pub fn is_shortcut(&self) -> bool {
        self.mime_type == MIME_SHORTCUT
    }

    pub fn is_google_workspace(&self) -> bool {
        let m = self.effective_mime();
        m.starts_with("application/vnd.google-apps.") && m != MIME_FOLDER && m != MIME_SHORTCUT
    }

    pub fn is_google_doc(&self) -> bool {
        self.effective_mime() == MIME_DOC
    }

    pub fn is_google_sheet(&self) -> bool {
        self.effective_mime() == MIME_SHEET
    }

    pub fn is_google_slide(&self) -> bool {
        self.effective_mime() == MIME_SLIDE
    }

    pub fn is_image(&self) -> bool {
        let m = self.effective_mime();
        m.starts_with("image/")
            || matches!(
                self.extension_lower().as_deref(),
                Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
            )
    }

    pub fn is_pdf(&self) -> bool {
        self.effective_mime() == "application/pdf"
            || self.extension_lower().as_deref() == Some("pdf")
    }

    pub fn is_text_like(&self) -> bool {
        let m = self.effective_mime();
        if m.starts_with("text/")
            || matches!(
                m,
                "application/json"
                    | "application/xml"
                    | "application/javascript"
                    | "application/x-yaml"
                    | "application/toml"
                    | "application/x-sh"
                    | "application/sql"
            )
        {
            return true;
        }
        matches!(
            self.extension_lower().as_deref(),
            Some(
                "txt"
                    | "md"
                    | "markdown"
                    | "json"
                    | "yaml"
                    | "yml"
                    | "toml"
                    | "csv"
                    | "tsv"
                    | "rs"
                    | "py"
                    | "js"
                    | "ts"
                    | "tsx"
                    | "jsx"
                    | "go"
                    | "c"
                    | "h"
                    | "cpp"
                    | "hpp"
                    | "java"
                    | "kt"
                    | "sh"
                    | "bash"
                    | "zsh"
                    | "fish"
                    | "html"
                    | "css"
                    | "xml"
                    | "sql"
                    | "ini"
                    | "conf"
                    | "cfg"
                    | "env"
                    | "log"
                    | "diff"
                    | "patch"
                    | "dockerfile"
                    | "makefile"
            )
        )
    }

    pub fn extension_lower(&self) -> Option<String> {
        let (_, ext) = self.name.rsplit_once('.')?;
        if ext.is_empty() || ext.contains('/') {
            None
        } else {
            Some(ext.to_ascii_lowercase())
        }
    }

    pub fn owner_display(&self) -> String {
        if let Some(owner) = self.owners.first() {
            if owner.me {
                "me".to_string()
            } else if !owner.display_name.is_empty() {
                owner.display_name.clone()
            } else if !owner.email_address.is_empty() {
                owner.email_address.clone()
            } else {
                "—".to_string()
            }
        } else if self.is_shared_drive {
            "Shared Drive".to_string()
        } else {
            "—".to_string()
        }
    }

    pub fn kind_label(&self) -> &'static str {
        if self.is_shared_drive {
            return "Shared Drive";
        }
        match self.effective_mime() {
            MIME_FOLDER => "Folder",
            MIME_DOC => "Google Doc",
            MIME_SHEET => "Google Sheet",
            MIME_SLIDE => "Google Slides",
            MIME_DRAWING => "Google Drawing",
            MIME_FORM => "Google Form",
            "application/pdf" => "PDF",
            m if m.starts_with("image/") => "Image",
            m if m.starts_with("video/") => "Video",
            m if m.starts_with("audio/") => "Audio",
            m if m.starts_with("text/markdown") => "Markdown",
            m if m.starts_with("text/") => "Text",
            "application/json" => "JSON",
            "application/zip" | "application/x-tar" | "application/gzip" => "Archive",
            _ => {
                if self.is_text_like() {
                    "Text/Code"
                } else {
                    "File"
                }
            }
        }
    }

    /// Return supported export options when downloading a Google Workspace native file.
    pub fn export_options(&self) -> Vec<ExportOption> {
        match self.effective_mime() {
            MIME_DOC => vec![
                ExportOption {
                    label: "PDF Document (.pdf)",
                    ext: "pdf",
                    mime_type: "application/pdf",
                },
                ExportOption {
                    label: "Word Document (.docx)",
                    ext: "docx",
                    mime_type:
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                },
                ExportOption {
                    label: "Markdown (.md)",
                    ext: "md",
                    mime_type: "text/markdown",
                },
                ExportOption {
                    label: "Plain Text (.txt)",
                    ext: "txt",
                    mime_type: "text/plain",
                },
            ],
            MIME_SHEET => vec![
                ExportOption {
                    label: "Excel Workbook (.xlsx)",
                    ext: "xlsx",
                    mime_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                },
                ExportOption {
                    label: "CSV Spreadsheet (.csv)",
                    ext: "csv",
                    mime_type: "text/csv",
                },
                ExportOption {
                    label: "PDF Document (.pdf)",
                    ext: "pdf",
                    mime_type: "application/pdf",
                },
            ],
            MIME_SLIDE => vec![
                ExportOption {
                    label: "PDF Document (.pdf)",
                    ext: "pdf",
                    mime_type: "application/pdf",
                },
                ExportOption {
                    label: "PowerPoint (.pptx)",
                    ext: "pptx",
                    mime_type:
                        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                },
                ExportOption {
                    label: "Plain Text (.txt)",
                    ext: "txt",
                    mime_type: "text/plain",
                },
            ],
            MIME_DRAWING => vec![
                ExportOption {
                    label: "PNG Image (.png)",
                    ext: "png",
                    mime_type: "image/png",
                },
                ExportOption {
                    label: "SVG Vector (.svg)",
                    ext: "svg",
                    mime_type: "image/svg+xml",
                },
                ExportOption {
                    label: "PDF Document (.pdf)",
                    ext: "pdf",
                    mime_type: "application/pdf",
                },
            ],
            _ => Vec::new(),
        }
    }

    /// Best web URL for opening this item in the browser.
    pub fn browser_url(&self) -> String {
        if let Some(ref link) = self.web_view_link {
            if !link.trim().is_empty() {
                return link.clone();
            }
        }
        let id = self.effective_id();
        if self.is_folder() {
            format!("https://drive.google.com/drive/folders/{id}")
        } else {
            format!("https://drive.google.com/file/d/{id}/view")
        }
    }

    /// Icon glyph and accent color for this item under the configured [`IconStyle`].
    pub fn icon_and_color(&self, style: IconStyle) -> (&'static str, Color) {
        if self.is_shared_drive {
            return match style {
                IconStyle::Nerd => ("󰊶", theme::MOCHA_SAPPHIRE),
                IconStyle::Unicode => ("▣", theme::MOCHA_SAPPHIRE),
                IconStyle::Ascii => ("[D]", theme::MOCHA_SAPPHIRE),
            };
        }
        if self.is_folder() {
            let icon = match style {
                IconStyle::Nerd => {
                    if self.is_shortcut() {
                        ""
                    } else if self.shared {
                        "󰉌"
                    } else {
                        ""
                    }
                }
                IconStyle::Unicode => "▸",
                IconStyle::Ascii => "[/]",
            };
            return (icon, theme::MOCHA_BLUE);
        }

        match self.effective_mime() {
            MIME_DOC => (
                match style {
                    IconStyle::Nerd => "󰈙",
                    IconStyle::Unicode => "▤",
                    IconStyle::Ascii => "[doc]",
                },
                theme::MOCHA_SAPPHIRE,
            ),
            MIME_SHEET => (
                match style {
                    IconStyle::Nerd => "󰈛",
                    IconStyle::Unicode => "▦",
                    IconStyle::Ascii => "[xls]",
                },
                theme::MOCHA_GREEN,
            ),
            MIME_SLIDE => (
                match style {
                    IconStyle::Nerd => "󰈧",
                    IconStyle::Unicode => "▥",
                    IconStyle::Ascii => "[ppt]",
                },
                theme::MOCHA_YELLOW,
            ),
            MIME_DRAWING => (
                match style {
                    IconStyle::Nerd => "󰈟",
                    IconStyle::Unicode => "◈",
                    IconStyle::Ascii => "[drw]",
                },
                theme::MOCHA_PEACH,
            ),
            MIME_FORM => (
                match style {
                    IconStyle::Nerd => "󰝖",
                    IconStyle::Unicode => "☑",
                    IconStyle::Ascii => "[frm]",
                },
                theme::MOCHA_MAUVE,
            ),
            "application/pdf" => (
                match style {
                    IconStyle::Nerd => "󰈦",
                    IconStyle::Unicode => "◫",
                    IconStyle::Ascii => "[pdf]",
                },
                theme::MOCHA_RED,
            ),
            m if m.starts_with("image/") => (
                match style {
                    IconStyle::Nerd => "󰈟",
                    IconStyle::Unicode => "▣",
                    IconStyle::Ascii => "[img]",
                },
                theme::MOCHA_MAUVE,
            ),
            m if m.starts_with("video/") => (
                match style {
                    IconStyle::Nerd => "󰈫",
                    IconStyle::Unicode => "▶",
                    IconStyle::Ascii => "[vid]",
                },
                theme::MOCHA_PINK,
            ),
            m if m.starts_with("audio/") => (
                match style {
                    IconStyle::Nerd => "󰈣",
                    IconStyle::Unicode => "♪",
                    IconStyle::Ascii => "[aud]",
                },
                theme::MOCHA_TEAL,
            ),
            "application/zip" | "application/x-tar" | "application/gzip" => (
                match style {
                    IconStyle::Nerd => "󰗄",
                    IconStyle::Unicode => "◧",
                    IconStyle::Ascii => "[zip]",
                },
                theme::MOCHA_PEACH,
            ),
            _ => {
                if self.is_text_like() {
                    let ext = self.extension_lower();
                    let nerd = match ext.as_deref() {
                        Some("md" | "markdown") => "󰍔",
                        Some("rs") => "",
                        Some("py") => "",
                        Some("js" | "ts" | "tsx" | "jsx") => "",
                        Some("json" | "toml" | "yaml" | "yml") => "",
                        Some("csv" | "tsv") => "󰈛",
                        _ => "󰈙",
                    };
                    (
                        match style {
                            IconStyle::Nerd => nerd,
                            IconStyle::Unicode => "≡",
                            IconStyle::Ascii => "[txt]",
                        },
                        theme::MOCHA_TEAL,
                    )
                } else {
                    (
                        match style {
                            IconStyle::Nerd => "󰈔",
                            IconStyle::Unicode => "·",
                            IconStyle::Ascii => "[f]",
                        },
                        theme::MOCHA_TEXT,
                    )
                }
            }
        }
    }
}

/// A permission entry on a Google Drive item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DrivePermission {
    pub id: String,
    #[serde(rename = "type", default)]
    pub perm_type: String,
    #[serde(default)]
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
    pub fn principal_label(&self) -> String {
        match self.perm_type.as_str() {
            "anyone" => "Anyone with the link".to_string(),
            "domain" => format!(
                "Domain: {}",
                self.domain.as_deref().unwrap_or("(organization)")
            ),
            _ => match (&self.display_name, &self.email_address) {
                (Some(n), Some(e)) if !n.is_empty() && n != e => format!("{n} <{e}>"),
                (_, Some(e)) if !e.is_empty() => e.clone(),
                (Some(n), _) if !n.is_empty() => n.clone(),
                _ => self.perm_type.clone(),
            },
        }
    }

    pub fn role_display(&self) -> &'static str {
        match self.role.as_str() {
            "owner" => "Owner",
            "organizer" => "Manager",
            "fileOrganizer" => "Content Mgr",
            "writer" => "Editor",
            "commenter" => "Commenter",
            "reader" => "Viewer",
            _ => "Member",
        }
    }
}

/// Account metadata and storage quota from Google Drive `/about`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DriveAbout {
    #[serde(default)]
    pub user_email: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub storage_usage: Option<u64>,
    #[serde(default)]
    pub storage_limit: Option<u64>,
}

/// Sort criteria for directory listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortKey {
    #[default]
    Name,
    Modified,
    Size,
    Kind,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Modified => "Modified",
            Self::Size => "Size",
            Self::Kind => "Type",
        }
    }
}

/// Sort configuration for file listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortOrder {
    pub key: SortKey,
    pub reverse: bool,
    pub dirs_first: bool,
}

impl Default for SortOrder {
    fn default() -> Self {
        Self {
            key: SortKey::Name,
            reverse: false,
            dirs_first: true,
        }
    }
}

/// Sort a slice of [`DriveItem`]s according to `order`.
pub fn sort_items(items: &mut [DriveItem], order: SortOrder) {
    items.sort_by(|a, b| {
        if order.dirs_first {
            let af = a.is_folder();
            let bf = b.is_folder();
            if af != bf {
                return if af {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
        let ord = match order.key {
            SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortKey::Modified => a.modified_time.cmp(&b.modified_time),
            SortKey::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
            SortKey::Kind => a
                .kind_label()
                .cmp(b.kind_label())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        };
        if order.reverse {
            ord.reverse()
        } else {
            ord
        }
    });
}

/// Creation type chosen in the `a` Smart Create modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CreateKind {
    /// Trailing `/` creates a Folder; otherwise creates a blank text file.
    #[default]
    Auto,
    Folder,
    EmptyFile,
    GoogleDoc,
    GoogleSheet,
    GoogleSlide,
}

impl CreateKind {
    pub const ALL: [CreateKind; 6] = [
        Self::Auto,
        Self::Folder,
        Self::EmptyFile,
        Self::GoogleDoc,
        Self::GoogleSheet,
        Self::GoogleSlide,
    ];

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|k| *k == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|k| *k == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (end with / for folder)",
            Self::Folder => "Folder",
            Self::EmptyFile => "Empty File",
            Self::GoogleDoc => "Google Doc",
            Self::GoogleSheet => "Google Sheet",
            Self::GoogleSlide => "Google Slides",
        }
    }

    /// Resolve effective `(clean_name, mime_type)` for creation.
    pub fn resolve(self, raw_name: &str) -> Option<(String, &'static str)> {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        match self {
            Self::Auto => {
                if let Some(stripped) = trimmed.strip_suffix('/') {
                    let clean = stripped.trim();
                    if clean.is_empty() {
                        None
                    } else {
                        Some((clean.to_string(), MIME_FOLDER))
                    }
                } else {
                    Some((trimmed.to_string(), "text/plain"))
                }
            }
            Self::Folder => Some((trimmed.trim_end_matches('/').to_string(), MIME_FOLDER)),
            Self::EmptyFile => Some((trimmed.to_string(), "text/plain")),
            Self::GoogleDoc => Some((trimmed.to_string(), MIME_DOC)),
            Self::GoogleSheet => Some((trimmed.to_string(), MIME_SHEET)),
            Self::GoogleSlide => Some((trimmed.to_string(), MIME_SLIDE)),
        }
    }
}

/// Kind of background task tracked in the `w` Task Queue modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Download,
    Upload,
    Copy,
    Move,
    Delete,
    EditSync,
}

impl TaskKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Download => "Download",
            Self::Upload => "Upload",
            Self::Copy => "Copy",
            Self::Move => "Move",
            Self::Delete => "Delete",
            Self::EditSync => "Sync Edit",
        }
    }
}

/// Lifecycle state of a background transfer/mutation task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Running { progress_pct: Option<u8> },
    Done,
    Failed(String),
}

/// A tracked background task in the `w` Tasks modal.
#[derive(Debug, Clone)]
pub struct TaskEntry {
    pub id: u64,
    pub kind: TaskKind,
    pub label: String,
    pub detail: String,
    pub status: TaskStatus,
    pub started_at: DateTime<Utc>,
}

/// Format byte sizes in compact human-readable form (e.g., `1.4M`, `320K`).
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    let b = bytes as f64;
    if b >= TB {
        format!("{:.1}T", b / TB)
    } else if b >= GB {
        format!("{:.1}G", b / GB)
    } else if b >= MB {
        format!("{:.1}M", b / MB)
    } else if b >= KB {
        format!("{:.0}K", b / KB)
    } else {
        format!("{bytes}B")
    }
}

/// Format a UTC timestamp concisely relative to `now` (e.g. `5m`, `3h`, `Dec 24`, `2025-11-02`).
pub fn format_compact_time(dt: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let delta = now.signed_duration_since(dt);
    let secs = delta.num_seconds();
    if secs < 0 {
        return dt.format("%Y-%m-%d").to_string();
    }
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else if secs < 86_400 * 180 {
        dt.format("%b %d").to_string()
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

/// Extract a Google Drive file or folder ID from a Drive/Docs/Sheets/Slides URL or raw ID.
pub fn parse_file_id_or_url(input: &str) -> String {
    let trimmed = input.trim();
    if !trimmed.contains("://") && !trimmed.contains('/') {
        return trimmed.to_string();
    }
    let patterns = [
        r"/folders/([a-zA-Z0-9_-]{10,})",
        r"/file/d/([a-zA-Z0-9_-]{10,})",
        r"/document/d/([a-zA-Z0-9_-]{10,})",
        r"/spreadsheets/d/([a-zA-Z0-9_-]{10,})",
        r"/presentation/d/([a-zA-Z0-9_-]{10,})",
        r"[?&]id=([a-zA-Z0-9_-]{10,})",
    ];
    for pat in patterns {
        if let Ok(re) = Regex::new(pat) {
            if let Some(cap) = re.captures(trimmed) {
                if let Some(m) = cap.get(1) {
                    return m.as_str().to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_items_puts_dirs_first_and_respects_reverse() {
        let mut items = vec![
            DriveItem {
                id: "1".into(),
                name: "zeta.txt".into(),
                mime_type: "text/plain".into(),
                size: Some(10),
                ..Default::default()
            },
            DriveItem {
                id: "2".into(),
                name: "AlphaFolder".into(),
                mime_type: MIME_FOLDER.into(),
                ..Default::default()
            },
            DriveItem {
                id: "3".into(),
                name: "beta.md".into(),
                mime_type: "text/markdown".into(),
                size: Some(200),
                ..Default::default()
            },
        ];

        sort_items(&mut items, SortOrder::default());
        assert_eq!(items[0].name, "AlphaFolder");
        assert_eq!(items[1].name, "beta.md");
        assert_eq!(items[2].name, "zeta.txt");

        sort_items(
            &mut items,
            SortOrder {
                key: SortKey::Size,
                reverse: true,
                dirs_first: true,
            },
        );
        assert_eq!(items[0].name, "AlphaFolder");
        assert_eq!(items[1].name, "beta.md");
        assert_eq!(items[2].name, "zeta.txt");
    }

    #[test]
    fn parse_file_id_or_url_extracts_ids_from_all_drive_urls() {
        assert_eq!(
            parse_file_id_or_url("https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOpQr"),
            "1AbCdEfGhIjKlMnOpQr"
        );
        assert_eq!(
            parse_file_id_or_url("https://docs.google.com/document/d/1XyZ9876543210abc/edit"),
            "1XyZ9876543210abc"
        );
        assert_eq!(
            parse_file_id_or_url("https://drive.google.com/open?id=1QwErTyUiOpAsDf"),
            "1QwErTyUiOpAsDf"
        );
        assert_eq!(parse_file_id_or_url("raw_file_id_123"), "raw_file_id_123");
    }

    #[test]
    fn create_kind_auto_detects_trailing_slash_as_folder() {
        assert_eq!(
            CreateKind::Auto.resolve("projects/"),
            Some(("projects".to_string(), MIME_FOLDER))
        );
        assert_eq!(
            CreateKind::Auto.resolve("notes.md"),
            Some(("notes.md".to_string(), "text/plain"))
        );
        assert_eq!(
            CreateKind::GoogleDoc.resolve("Design Doc"),
            Some(("Design Doc".to_string(), MIME_DOC))
        );
        assert_eq!(CreateKind::Auto.resolve("   "), None);
    }

    #[test]
    fn format_size_scales_cleanly() {
        assert_eq!(format_size(512), "512B");
        assert_eq!(format_size(2048), "2K");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0M");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0G");
    }
}
