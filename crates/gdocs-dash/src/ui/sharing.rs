//! Drive v3 Sharing & Permissions modal (`p` in Dashboard / DocPage, `P` in SheetPage).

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

const ROLES: [&str; 3] = ["reader", "commenter", "writer"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharingAction {
    None,
    Close,
    CopyLink(String),
    AddCollaborator {
        file_id: String,
        email: String,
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
        existing_anyone_id: Option<String>,
        new_role: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct SharingModal {
    pub open: bool,
    pub file: Option<DriveFile>,
    pub permissions: Vec<DrivePermission>,
    pub loading: bool,
    pub cursor: usize,
    pub adding: bool,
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
            cursor: 0,
            adding: false,
            email_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("collaborator@company.com"),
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
        self.cursor = 0;
        self.adding = false;
        self.email_input.clear();
        self.email_input.set_mode(ViMode::Insert);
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

    pub fn collaborators(&self) -> Vec<&DrivePermission> {
        self.permissions.iter().filter(|p| !p.is_anyone()).collect()
    }

    pub fn anyone_permission(&self) -> Option<&DrivePermission> {
        self.permissions.iter().find(|p| p.is_anyone())
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SharingAction {
        if !self.open {
            return SharingAction::None;
        }
        let Some(file) = self.file.clone() else {
            self.open = false;
            return SharingAction::Close;
        };

        if self.adding {
            if key.code == KeyCode::Tab {
                self.add_role_idx = (self.add_role_idx + 1) % ROLES.len();
                return SharingAction::None;
            }
            if key.code == KeyCode::Char('n') && key.modifiers.contains(KeyModifiers::CONTROL) {
                self.send_notify = !self.send_notify;
                return SharingAction::None;
            }
            if key.code == KeyCode::Esc && self.email_input.mode() == ViMode::Normal {
                self.adding = false;
                return SharingAction::None;
            }
            if key.code == KeyCode::Enter {
                let email = self.email_input.text().trim().to_string();
                if !email.is_empty() {
                    self.adding = false;
                    self.loading = true;
                    return SharingAction::AddCollaborator {
                        file_id: file.id,
                        email,
                        role: ROLES[self.add_role_idx].to_string(),
                        notify: self.send_notify,
                    };
                }
                return SharingAction::None;
            }
            match self.email_input.handle_key(key) {
                ViAction::Submit => {
                    let email = self.email_input.text().trim().to_string();
                    if !email.is_empty() {
                        self.adding = false;
                        self.loading = true;
                        return SharingAction::AddCollaborator {
                            file_id: file.id,
                            email,
                            role: ROLES[self.add_role_idx].to_string(),
                            notify: self.send_notify,
                        };
                    }
                }
                ViAction::Escape => {
                    self.adding = false;
                }
                _ => {}
            }
            return SharingAction::None;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('p') => {
                self.open = false;
                SharingAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                let n = self.collaborators().len();
                if n > 0 {
                    self.cursor = (self.cursor + 1) % n;
                }
                SharingAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let n = self.collaborators().len();
                if n > 0 {
                    self.cursor = (self.cursor + n - 1) % n;
                }
                SharingAction::None
            }
            KeyCode::Char('a') => {
                self.adding = true;
                self.email_input.clear();
                self.email_input.set_mode(ViMode::Insert);
                SharingAction::None
            }
            KeyCode::Char('y') => SharingAction::CopyLink(file.web_url()),
            KeyCode::Char('r') => {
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
            KeyCode::Char('g') => {
                let existing = self.anyone_permission();
                let (existing_id, next_role) = match existing {
                    None => (None, Some("reader".to_string())),
                    Some(p) if p.role == "reader" => {
                        (Some(p.id.clone()), Some("commenter".to_string()))
                    }
                    Some(p) if p.role == "commenter" => {
                        (Some(p.id.clone()), Some("writer".to_string()))
                    }
                    Some(p) => (Some(p.id.clone()), None), // Back to Restricted
                };
                self.loading = true;
                SharingAction::SetGeneralAccess {
                    file_id: file.id,
                    existing_anyone_id: existing_id,
                    new_role: next_role,
                }
            }
            _ => SharingAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(72, 20, area);
        Clear.render(rect, buf);

        let title = self
            .file
            .as_ref()
            .map(|f| format!(" Sharing & Permissions — {} ", f.name))
            .unwrap_or_else(|| " Sharing & Permissions ".to_string());
        let block = Block::default()
            .title(title)
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::accent_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 8 || inner.width < 24 {
            return None;
        }

        // General link access banner
        let (access_label, access_color) = match self.anyone_permission() {
            None => ("Restricted (only collaborators)", theme::MOCHA_OVERLAY2),
            Some(p) => (
                match p.role.as_str() {
                    "writer" => "Anyone with the link — Editor",
                    "commenter" => "Anyone with the link — Commenter",
                    _ => "Anyone with the link — Viewer",
                },
                theme::MOCHA_GREEN,
            ),
        };
        Paragraph::new(Line::from(vec![
            Span::styled(" General Access: ", theme::subtext_style()),
            Span::styled(
                access_label,
                Style::default()
                    .fg(access_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  [g: cycle]", theme::dim_style()),
        ]))
        .render(Rect::new(inner.x, inner.y, inner.width, 1), buf);

        Paragraph::new(Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            theme::border_style(),
        )))
        .render(Rect::new(inner.x, inner.y + 1, inner.width, 1), buf);

        let mut cursor_pos = None;
        let list_start_y = inner.y + 2;
        let list_end_y = inner.y + inner.height.saturating_sub(if self.adding { 5 } else { 2 });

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
                    "  No collaborators listed.",
                    theme::dim_style(),
                )))
                .render(Rect::new(inner.x, list_start_y, inner.width, 1), buf);
            } else {
                let mut lines = Vec::new();
                for (i, perm) in collabs.iter().enumerate() {
                    let sel = i == self.cursor && !self.adding;
                    let bg = if sel {
                        theme::TINT_SELECTION_BG
                    } else {
                        Color::Reset
                    };
                    let role_color = match perm.role.as_str() {
                        "owner" => theme::MOCHA_YELLOW,
                        "writer" => theme::MOCHA_GREEN,
                        "commenter" => theme::MOCHA_MAUVE,
                        _ => theme::MOCHA_SAPPHIRE,
                    };
                    lines.push(Line::from(vec![
                        Span::styled(if sel { "▸ " } else { "  " }, theme::accent_style().bg(bg)),
                        Span::styled(
                            format!("{:<11}", role_display(&perm.role)),
                            Style::default()
                                .fg(role_color)
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(perm.principal_label(), theme::text_style().bg(bg)),
                    ]));
                }
                Paragraph::new(lines).render(
                    Rect::new(
                        inner.x,
                        list_start_y,
                        inner.width,
                        list_end_y.saturating_sub(list_start_y),
                    ),
                    buf,
                );
            }
        }

        if self.adding {
            let add_y = list_end_y;
            let role = role_display(ROLES[self.add_role_idx]);
            let notify_lbl = if self.send_notify {
                "Notify:On"
            } else {
                "Notify:Off"
            };
            Paragraph::new(Line::from(vec![
                Span::styled(" Add Collaborator: ", theme::accent_style()),
                Span::styled(
                    format!("[Role: {role}] "),
                    Style::default().fg(theme::MOCHA_GREEN),
                ),
                Span::styled(format!("[{notify_lbl}] "), theme::dim_style()),
                Span::styled("(Tab role · Ctrl+N notify)", theme::dim_style()),
            ]))
            .render(Rect::new(inner.x, add_y, inner.width, 1), buf);

            let input_rect = Rect::new(inner.x + 1, add_y + 1, inner.width.saturating_sub(2), 1);
            cursor_pos = self.email_input.render(input_rect, buf, true);
        }

        let hint = if self.adding {
            "Enter: Share · Tab: Role · Ctrl+N: Notify · Esc (Normal): Cancel"
        } else {
            "a: Add · r: Cycle role · d: Remove · g: General access · y: Copy link · Esc: Close"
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
