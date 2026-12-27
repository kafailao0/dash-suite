//! Drive v3 Sharing & Permissions modal (`p` in Dashboard / DocPage / SheetPage Viewing mode).
//!
//! Features always-visible Add input with comma-separated multi-email batch share,
//! `Tab`/`Shift+Tab` focus cycling (`AddInput` / `List` / `GeneralAccess`),
//! proper `type == "domain"` handling in General Access, `f` `allowFileDiscovery` toggle,
//! `R` refresh, `g`/`G` jump, rounded role pills, and Nerd Font General Access icons.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::model::{DriveFile, DrivePermission};
use crate::ui::dashboard::{PILL_LEFT, PILL_RIGHT};

const ROLES: [&str; 3] = ["reader", "commenter", "writer"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShareFocus {
    AddInput,
    #[default]
    List,
    GeneralAccess,
}

impl ShareFocus {
    pub fn next(self) -> Self {
        match self {
            Self::AddInput => Self::List,
            Self::List => Self::GeneralAccess,
            Self::GeneralAccess => Self::AddInput,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::AddInput => Self::GeneralAccess,
            Self::List => Self::AddInput,
            Self::GeneralAccess => Self::List,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharingAction {
    None,
    Close,
    RequestDiscard,
    Refresh(String),
    CopyLink(String),
    AddCollaborators {
        file_id: String,
        emails: Vec<String>,
        role: String,
        notify: bool,
    },
    UpdateRole {
        file_id: String,
        permission_id: String,
        new_role: String,
    },
    RemovePermission {
        file_id: String,
        permission_id: String,
    },
    SetGeneralAccess {
        file_id: String,
        existing_id: Option<String>,
        existing_type: Option<String>,
        new_role: Option<String>,
        allow_file_discovery: Option<bool>,
    },
    ToggleFileDiscovery {
        file_id: String,
        permission_id: String,
        role: String,
        allow_file_discovery: bool,
    },
}

#[derive(Debug, Clone)]
pub struct SharingModal {
    pub open: bool,
    pub file: Option<DriveFile>,
    pub permissions: Vec<DrivePermission>,
    pub loading: bool,
    pub focus: ShareFocus,
    pub cursor: usize,
    pub email_input: ViInput,
    pub add_role_idx: usize,
    pub send_notify: bool,
}

impl Default for SharingModal {
    fn default() -> Self {
        Self {
            open: false,
            file: None,
            permissions: Vec::new(),
            loading: false,
            focus: ShareFocus::List,
            cursor: 0,
            email_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("alice@co.com, bob@co.com"),
            add_role_idx: 1, // commenter by default
            send_notify: true,
        }
    }
}

impl SharingModal {
    pub fn open_for(&mut self, file: DriveFile) {
        self.open = true;
        self.file = Some(file);
        self.permissions.clear();
        self.loading = true;
        self.focus = ShareFocus::List;
        self.cursor = 0;
        self.email_input.clear();
        self.email_input.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.email_input.clear();
    }

    pub fn has_draft(&self) -> bool {
        !self.email_input.text().trim().is_empty()
    }

    pub fn set_permissions(&mut self, perms: Vec<DrivePermission>) {
        self.loading = false;
        self.permissions = perms;
        let collab_count = self.collaborators().len();
        if collab_count > 0 {
            self.cursor = self.cursor.min(collab_count - 1);
        } else {
            self.cursor = 0;
        }
    }

    /// Collaborators strictly exclude `anyone` and `domain` (those live in General Access).
    pub fn collaborators(&self) -> Vec<&DrivePermission> {
        self.permissions
            .iter()
            .filter(|p| p.perm_type != "anyone" && p.perm_type != "domain")
            .collect()
    }

    /// Active General Access permission (`anyone` preferred, else `domain`).
    pub fn general_access_permission(&self) -> Option<&DrivePermission> {
        self.permissions
            .iter()
            .find(|p| p.perm_type == "anyone")
            .or_else(|| self.permissions.iter().find(|p| p.perm_type == "domain"))
    }

    fn parse_emails(&self) -> Vec<String> {
        self.email_input
            .text()
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    fn cycle_general_access(&mut self, file_id: String) -> SharingAction {
        let existing = self.general_access_permission();
        let (existing_id, existing_type, next_role, discovery) = match existing {
            None => (None, None, Some("reader".to_string()), Some(false)),
            Some(p) if p.role == "reader" => (
                Some(p.id.clone()),
                Some(p.perm_type.clone()),
                Some("commenter".to_string()),
                p.allow_file_discovery,
            ),
            Some(p) if p.role == "commenter" => (
                Some(p.id.clone()),
                Some(p.perm_type.clone()),
                Some("writer".to_string()),
                p.allow_file_discovery,
            ),
            Some(p) => (Some(p.id.clone()), Some(p.perm_type.clone()), None, None),
        };
        self.loading = true;
        SharingAction::SetGeneralAccess {
            file_id,
            existing_id,
            existing_type,
            new_role: next_role,
            allow_file_discovery: discovery,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SharingAction {
        if !self.open {
            return SharingAction::None;
        }
        let Some(file) = self.file.clone() else {
            self.open = false;
            return SharingAction::Close;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // Tab / Shift+Tab always cycles AddInput <-> List <-> GeneralAccess
        if key.code == KeyCode::Tab {
            self.focus = self.focus.next();
            if self.focus == ShareFocus::AddInput {
                self.email_input.set_mode(ViMode::Insert);
            }
            return SharingAction::None;
        }
        if key.code == KeyCode::BackTab {
            self.focus = self.focus.prev();
            if self.focus == ShareFocus::AddInput {
                self.email_input.set_mode(ViMode::Insert);
            }
            return SharingAction::None;
        }

        if self.focus == ShareFocus::AddInput {
            if ctrl && key.code == KeyCode::Char('r') {
                self.add_role_idx = (self.add_role_idx + 1) % ROLES.len();
                return SharingAction::None;
            }
            if ctrl && key.code == KeyCode::Char('n') {
                self.send_notify = !self.send_notify;
                return SharingAction::None;
            }
            if key.code == KeyCode::Esc && self.email_input.mode() == ViMode::Normal {
                if self.has_draft() {
                    return SharingAction::RequestDiscard;
                }
                self.open = false;
                return SharingAction::Close;
            }
            if key.code == KeyCode::Enter {
                let emails = self.parse_emails();
                if !emails.is_empty() {
                    self.email_input.clear();
                    self.loading = true;
                    return SharingAction::AddCollaborators {
                        file_id: file.id,
                        emails,
                        role: ROLES[self.add_role_idx].to_string(),
                        notify: self.send_notify,
                    };
                }
                return SharingAction::None;
            }
            match self.email_input.handle_key(key) {
                ViAction::Submit => {
                    let emails = self.parse_emails();
                    if !emails.is_empty() {
                        self.email_input.clear();
                        self.loading = true;
                        return SharingAction::AddCollaborators {
                            file_id: file.id,
                            emails,
                            role: ROLES[self.add_role_idx].to_string(),
                            notify: self.send_notify,
                        };
                    }
                }
                ViAction::Escape => {
                    if self.has_draft() {
                        return SharingAction::RequestDiscard;
                    }
                    self.focus = ShareFocus::List;
                }
                _ => {}
            }
            return SharingAction::None;
        }

        // Common keys for List and GeneralAccess focus
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('p') => {
                if self.has_draft() {
                    return SharingAction::RequestDiscard;
                }
                self.open = false;
                SharingAction::Close
            }
            KeyCode::Char('a') => {
                self.focus = ShareFocus::AddInput;
                self.email_input.set_mode(ViMode::Insert);
                SharingAction::None
            }
            KeyCode::Char('R') => {
                self.loading = true;
                SharingAction::Refresh(file.id)
            }
            KeyCode::Char('y') => SharingAction::CopyLink(file.web_url()),
            KeyCode::Char('f') => {
                if let Some(p) = self.general_access_permission() {
                    let next_discover = !p.allow_file_discovery.unwrap_or(false);
                    let pid = p.id.clone();
                    let role = p.role.clone();
                    self.loading = true;
                    return SharingAction::ToggleFileDiscovery {
                        file_id: file.id,
                        permission_id: pid,
                        role,
                        allow_file_discovery: next_discover,
                    };
                }
                SharingAction::None
            }
            _ => match self.focus {
                ShareFocus::List => match key.code {
                    KeyCode::Char('j') | KeyCode::Down => {
                        let n = self.collaborators().len();
                        if n > 0 {
                            self.cursor = (self.cursor + 1).min(n - 1);
                        }
                        SharingAction::None
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.cursor = self.cursor.saturating_sub(1);
                        SharingAction::None
                    }
                    KeyCode::Char('g') | KeyCode::Home => {
                        self.cursor = 0;
                        SharingAction::None
                    }
                    KeyCode::Char('G') | KeyCode::End => {
                        let n = self.collaborators().len();
                        self.cursor = n.saturating_sub(1);
                        SharingAction::None
                    }
                    KeyCode::Char('r') | KeyCode::Enter => {
                        let target = self.collaborators().get(self.cursor).and_then(|perm| {
                            if perm.role == "owner" {
                                None
                            } else {
                                Some((perm.id.clone(), next_role_label(&perm.role).to_string()))
                            }
                        });
                        if let Some((permission_id, new_role)) = target {
                            self.loading = true;
                            return SharingAction::UpdateRole {
                                file_id: file.id,
                                permission_id,
                                new_role,
                            };
                        }
                        SharingAction::None
                    }
                    KeyCode::Char('d') | KeyCode::Char('x') => {
                        let target = self.collaborators().get(self.cursor).and_then(|perm| {
                            if perm.role == "owner" {
                                None
                            } else {
                                Some(perm.id.clone())
                            }
                        });
                        if let Some(permission_id) = target {
                            self.loading = true;
                            return SharingAction::RemovePermission {
                                file_id: file.id,
                                permission_id,
                            };
                        }
                        SharingAction::None
                    }
                    _ => SharingAction::None,
                },
                ShareFocus::GeneralAccess => match key.code {
                    KeyCode::Enter
                    | KeyCode::Char(' ')
                    | KeyCode::Char('r')
                    | KeyCode::Char('l')
                    | KeyCode::Right => self.cycle_general_access(file.id),
                    _ => SharingAction::None,
                },
                ShareFocus::AddInput => SharingAction::None,
            },
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(76, 23, area);
        Clear.render(rect, buf);

        let title = self
            .file
            .as_ref()
            .map(|f| format!(" Sharing & Permissions — {} ", f.name))
            .unwrap_or_else(|| " Sharing & Permissions ".to_string());
        let block = Block::default()
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 12 || inner.width < 28 {
            return None;
        }

        // 1. Always-visible Add Collaborators section (top)
        let add_focused = self.focus == ShareFocus::AddInput;
        let role_lbl = role_display(ROLES[self.add_role_idx]);
        let notify_lbl = if self.send_notify {
            "Notify:On"
        } else {
            "Notify:Off"
        };
        Paragraph::new(Line::from(vec![
            Span::styled(
                if add_focused { "▶ " } else { "  " },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Add people (comma-separated): ",
                if add_focused {
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::subtext_style()
                },
            ),
            Span::styled(
                format!("[Role: {role_lbl}] "),
                Style::default()
                    .fg(theme::MOCHA_GREEN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("[{notify_lbl}]"), theme::dim_style()),
        ]))
        .render(Rect::new(inner.x, inner.y, inner.width, 1), buf);

        let input_box = Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), 3);
        let input_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(if add_focused {
                theme::focused_border_style()
            } else {
                theme::border_style()
            })
            .style(Style::default().bg(Color::Reset));
        let input_inner = input_block.inner(input_box);
        input_block.render(input_box, buf);
        let cursor_pos = self.email_input.render(input_inner, buf, add_focused);

        // 2. Collaborators List section (middle)
        let list_header_y = inner.y + 4;
        let list_focused = self.focus == ShareFocus::List;
        let collabs_count = self.collaborators().len();
        Paragraph::new(Line::from(vec![
            Span::styled(
                if list_focused { "▶ " } else { "  " },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("People with access ({collabs_count})"),
                if list_focused {
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::subtext_style()
                },
            ),
        ]))
        .render(Rect::new(inner.x, list_header_y, inner.width, 1), buf);

        let list_start_y = list_header_y + 1;
        let ga_start_y = inner.y + inner.height.saturating_sub(5);
        let list_h = ga_start_y.saturating_sub(list_start_y);

        if self.loading {
            Paragraph::new(Line::from(Span::styled(
                "  Loading permissions from Google Drive...",
                theme::info_style(),
            )))
            .render(Rect::new(inner.x, list_start_y, inner.width, 1), buf);
        } else {
            let collabs = self.collaborators();
            if collabs.is_empty() {
                Paragraph::new(Line::from(Span::styled(
                    "  No individual collaborators listed.",
                    theme::dim_style(),
                )))
                .render(Rect::new(inner.x, list_start_y, inner.width, 1), buf);
            } else {
                let mut lines = Vec::new();
                for (i, perm) in collabs.iter().enumerate() {
                    let sel = i == self.cursor && list_focused;
                    let bg = if sel {
                        theme::MOCHA_SURFACE0
                    } else {
                        Color::Reset
                    };
                    let role_color = match perm.role.as_str() {
                        "owner" => theme::MOCHA_YELLOW,
                        "writer" => theme::MOCHA_GREEN,
                        "commenter" => theme::MOCHA_MAUVE,
                        _ => theme::MOCHA_SAPPHIRE,
                    };
                    let role_txt = role_display(&perm.role);
                    let mut spans = vec![
                        Span::styled(
                            if sel { "▶ " } else { "  " },
                            Style::default()
                                .fg(theme::MOCHA_BLUE)
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(PILL_LEFT, Style::default().fg(role_color).bg(bg)),
                        Span::styled(
                            role_txt,
                            Style::default()
                                .fg(theme::MOCHA_CRUST)
                                .bg(role_color)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(PILL_RIGHT, Style::default().fg(role_color).bg(bg)),
                        Span::styled("  ", Style::default().bg(bg)),
                        Span::styled(perm.principal_label(), theme::text_style().bg(bg)),
                    ];
                    if perm.role == "owner" {
                        spans.push(Span::styled(" (immutable)", theme::dim_style().bg(bg)));
                    }
                    lines.push(Line::from(spans).style(Style::default().bg(bg)));
                }
                Paragraph::new(lines)
                    .render(Rect::new(inner.x, list_start_y, inner.width, list_h), buf);
            }
        }

        // 3. General Access section (bottom)
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            theme::border_style(),
        )))
        .render(Rect::new(inner.x, ga_start_y, inner.width, 1), buf);

        let ga_focused = self.focus == ShareFocus::GeneralAccess;
        let ga_bg = if ga_focused {
            theme::MOCHA_SURFACE0
        } else {
            Color::Reset
        };
        let (ga_icon, access_label, access_color, discover_opt) =
            match self.general_access_permission() {
                None => (
                    "\u{f023}",
                    "Restricted (only people with access)".to_string(),
                    theme::MOCHA_OVERLAY2,
                    None,
                ),
                Some(p) if p.perm_type == "domain" => {
                    let dom = p.domain.as_deref().unwrap_or("organization");
                    (
                        "\u{f1ad}",
                        format!("Domain ({dom}) — {}", role_display(&p.role)),
                        theme::MOCHA_SAPPHIRE,
                        Some(p.allow_file_discovery.unwrap_or(false)),
                    )
                }
                Some(p) => (
                    "\u{f0ac}",
                    format!("Anyone with the link — {}", role_display(&p.role)),
                    theme::MOCHA_GREEN,
                    Some(p.allow_file_discovery.unwrap_or(false)),
                ),
            };

        Paragraph::new(Line::from(vec![
            Span::styled(
                if ga_focused { "▶ " } else { "  " },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(ga_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("General Access: ", theme::subtext_style().bg(ga_bg)),
            Span::styled(
                format!("{ga_icon} {access_label}"),
                Style::default()
                    .fg(access_color)
                    .bg(ga_bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(Style::default().bg(ga_bg))
        .render(Rect::new(inner.x, ga_start_y + 1, inner.width, 1), buf);

        if let Some(discoverable) = discover_opt {
            let cb = if discoverable { "[x]" } else { "[ ]" };
            Paragraph::new(Line::from(vec![
                Span::raw("    "),
                Span::styled(
                    "[f] ",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{cb} Allow file discovery in search"),
                    theme::subtext_style(),
                ),
            ]))
            .render(Rect::new(inner.x, ga_start_y + 2, inner.width, 1), buf);
        }

        let hint = match self.focus {
            ShareFocus::AddInput => {
                "Enter: Share · Ctrl+R: Role · Ctrl+N: Notify · Tab: Next section · Esc: Close"
            }
            ShareFocus::List => {
                "r: Role · d: Remove · g/G: Jump · a: Add · R: Refresh · y: Copy · Tab: Section"
            }
            ShareFocus::GeneralAccess => {
                "Enter/Space: Cycle access · f: Discovery · R: Refresh · y: Copy · Tab: Section"
            }
        };
        Paragraph::new(Line::from(Span::styled(hint, theme::dim_style()))).render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width.saturating_sub(2),
                1,
            ),
            buf,
        );

        cursor_pos
    }
}

fn next_role_label(role: &str) -> &'static str {
    match role {
        "reader" => "commenter",
        "commenter" => "writer",
        _ => "reader",
    }
}

fn role_display(role: &str) -> &'static str {
    match role {
        "owner" => "Owner",
        "writer" => "Editor",
        "commenter" => "Commenter",
        _ => "Viewer",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_permissions_go_to_general_access_not_collaborators() {
        let mut modal = SharingModal::default();
        modal.set_permissions(vec![
            DrivePermission {
                id: "1".into(),
                perm_type: "user".into(),
                role: "owner".into(),
                email_address: Some("me@co.com".into()),
                display_name: Some("Me".into()),
                domain: None,
                allow_file_discovery: None,
            },
            DrivePermission {
                id: "2".into(),
                perm_type: "domain".into(),
                role: "reader".into(),
                email_address: None,
                display_name: None,
                domain: Some("co.com".into()),
                allow_file_discovery: Some(true),
            },
        ]);

        assert_eq!(modal.collaborators().len(), 1);
        assert_eq!(modal.collaborators()[0].id, "1");
        let ga = modal.general_access_permission().unwrap();
        assert_eq!(ga.perm_type, "domain");
        assert_eq!(ga.allow_file_discovery, Some(true));
    }

    #[test]
    fn parses_comma_separated_batch_emails() {
        let mut modal = SharingModal::default();
        modal.email_input.set_text("a@co.com, b@co.com; c@co.com ");
        assert_eq!(
            modal.parse_emails(),
            vec!["a@co.com", "b@co.com", "c@co.com"]
        );
    }
}
