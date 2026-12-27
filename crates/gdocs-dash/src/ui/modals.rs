//! Dashboard modals: Create New Doc/Sheet (`n`) and Snooze (`z`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::model::FileKind;
use crate::state::SnoozePreset;

// ---------------------------------------------------------------------------
// Create New Document / Spreadsheet Modal (`n`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateModalAction {
    None,
    Cancel,
    Create { title: String, kind: FileKind },
}

#[derive(Debug, Clone)]
pub struct CreateFileModal {
    pub open: bool,
    pub kind: FileKind,
    pub title_input: ViInput,
}

impl Default for CreateFileModal {
    fn default() -> Self {
        Self {
            open: false,
            kind: FileKind::Doc,
            title_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Enter document title..."),
        }
    }
}

impl CreateFileModal {
    pub fn open_with_kind(&mut self, kind: FileKind) {
        self.open = true;
        self.kind = kind;
        self.title_input.clear();
        self.title_input.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CreateModalAction {
        if !self.open {
            return CreateModalAction::None;
        }
        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            self.kind = match self.kind {
                FileKind::Doc => FileKind::Sheet,
                FileKind::Sheet => FileKind::Doc,
            };
            return CreateModalAction::None;
        }
        if key.code == KeyCode::Esc && self.title_input.mode() == ViMode::Normal {
            self.open = false;
            return CreateModalAction::Cancel;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.open = false;
            return CreateModalAction::Cancel;
        }
        if key.code == KeyCode::Enter {
            let title = self.title_input.text().trim().to_string();
            let kind = self.kind;
            self.open = false;
            return CreateModalAction::Create { title, kind };
        }
        match self.title_input.handle_key(key) {
            ViAction::Submit => {
                let title = self.title_input.text().trim().to_string();
                let kind = self.kind;
                self.open = false;
                CreateModalAction::Create { title, kind }
            }
            ViAction::Escape => {
                self.open = false;
                CreateModalAction::Cancel
            }
            _ => CreateModalAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(60, 10, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(" New Google Workspace File ")
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::accent_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 6 || inner.width < 20 {
            return None;
        }

        let doc_style = if self.kind == FileKind::Doc {
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::dim_style()
        };
        let sheet_style = if self.kind == FileKind::Sheet {
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_GREEN)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::dim_style()
        };

        let type_line = Line::from(vec![
            Span::styled("Type:  ", theme::subtext_style()),
            Span::styled(" 󰈙 Google Doc ", doc_style),
            Span::raw("  "),
            Span::styled(" 󰈛 Google Sheet ", sheet_style),
            Span::styled("  (Tab to toggle)", theme::dim_style()),
        ]);
        Paragraph::new(type_line)
            .render(Rect::new(inner.x + 1, inner.y + 1, inner.width - 2, 1), buf);

        let label = Line::from(Span::styled("Title:", theme::subtext_style()));
        Paragraph::new(label).render(Rect::new(inner.x + 1, inner.y + 3, inner.width - 2, 1), buf);

        let input_rect = Rect::new(inner.x + 1, inner.y + 4, inner.width - 2, 1);
        let cursor = self.title_input.render(input_rect, buf, true);

        let hint = Line::from(Span::styled(
            "Enter: Create in My Drive · Tab: Doc/Sheet · Esc: Cancel",
            theme::dim_style(),
        ));
        Paragraph::new(hint).render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width - 2,
                1,
            ),
            buf,
        );

        cursor
    }
}

// ---------------------------------------------------------------------------
// Snooze Modal (`z`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnoozeModalAction {
    None,
    Cancel,
    Snooze(SnoozePreset),
    Unsnooze,
}

#[derive(Debug, Clone, Default)]
pub struct SnoozeModal {
    pub open: bool,
    pub file_name: String,
    pub is_currently_snoozed: bool,
    pub cursor: usize,
}

impl SnoozeModal {
    pub fn open_for(&mut self, file_name: impl Into<String>, is_currently_snoozed: bool) {
        self.open = true;
        self.file_name = file_name.into();
        self.is_currently_snoozed = is_currently_snoozed;
        self.cursor = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    fn option_count(&self) -> usize {
        SnoozePreset::ALL.len() + usize::from(self.is_currently_snoozed)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SnoozeModalAction {
        if !self.open {
            return SnoozeModalAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                SnoozeModalAction::Cancel
            }
            KeyCode::Char('j') | KeyCode::Down => {
                let count = self.option_count();
                if count > 0 {
                    self.cursor = (self.cursor + 1) % count;
                }
                SnoozeModalAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let count = self.option_count();
                if count > 0 {
                    self.cursor = (self.cursor + count - 1) % count;
                }
                SnoozeModalAction::None
            }
            KeyCode::Char('1') => {
                self.open = false;
                SnoozeModalAction::Snooze(SnoozePreset::OneHour)
            }
            KeyCode::Char('2') => {
                self.open = false;
                SnoozeModalAction::Snooze(SnoozePreset::TomorrowMorning)
            }
            KeyCode::Char('3') => {
                self.open = false;
                SnoozeModalAction::Snooze(SnoozePreset::NextWeek)
            }
            KeyCode::Char('u') if self.is_currently_snoozed => {
                self.open = false;
                SnoozeModalAction::Unsnooze
            }
            KeyCode::Enter => {
                self.open = false;
                if let Some(&preset) = SnoozePreset::ALL.get(self.cursor) {
                    SnoozeModalAction::Snooze(preset)
                } else {
                    SnoozeModalAction::Unsnooze
                }
            }
            _ => SnoozeModalAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let height = 7 + self.option_count() as u16;
        let rect = centered_fixed_rect(52, height, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(" Snooze File ")
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::warning_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 4 || inner.width < 16 {
            return;
        }

        let header = Line::from(vec![
            Span::styled("File: ", theme::dim_style()),
            Span::styled(
                self.file_name.clone(),
                theme::text_style().add_modifier(Modifier::BOLD),
            ),
        ]);
        Paragraph::new(header).render(Rect::new(inner.x + 1, inner.y, inner.width - 2, 1), buf);

        let mut row_y = inner.y + 2;
        for (idx, preset) in SnoozePreset::ALL.iter().enumerate() {
            let selected = self.cursor == idx;
            let style = if selected {
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(theme::TINT_SELECTION_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::text_style()
            };
            let line = Line::from(vec![
                Span::styled(if selected { "▸ " } else { "  " }, theme::accent_style()),
                Span::styled(format!("[{}] ", idx + 1), theme::warning_style()),
                Span::styled(preset.label(), style),
            ]);
            Paragraph::new(line)
                .style(if selected {
                    Style::default().bg(theme::TINT_SELECTION_BG)
                } else {
                    Style::default()
                })
                .render(Rect::new(inner.x + 1, row_y, inner.width - 2, 1), buf);
            row_y += 1;
        }

        if self.is_currently_snoozed {
            let idx = SnoozePreset::ALL.len();
            let selected = self.cursor == idx;
            let line = Line::from(vec![
                Span::styled(if selected { "▸ " } else { "  " }, theme::accent_style()),
                Span::styled("[u] ", theme::success_style()),
                Span::styled("Unsnooze now", theme::text_style()),
            ]);
            Paragraph::new(line)
                .style(if selected {
                    Style::default().bg(theme::TINT_SELECTION_BG)
                } else {
                    Style::default()
                })
                .render(Rect::new(inner.x + 1, row_y, inner.width - 2, 1), buf);
        }

        let hint = Line::from(Span::styled(
            "Enter / 1-3: Select · j/k: Move · Esc: Cancel",
            theme::dim_style(),
        ));
        Paragraph::new(hint).render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width - 2,
                1,
            ),
            buf,
        );
    }
}

// ---------------------------------------------------------------------------
// Generic Text Prompt Modal (Link URL, Cell Note, Add/Rename Sheet Tab)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptPurpose {
    DocLink,
    SheetAddTab,
    SheetRenameTab,
    SheetCellNote { row: usize, col: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextPromptAction {
    None,
    Cancel,
    Submit {
        purpose: PromptPurpose,
        value: String,
    },
}

#[derive(Debug, Clone)]
pub struct TextPromptModal {
    pub open: bool,
    pub title: String,
    pub purpose: PromptPurpose,
    pub input: ViInput,
}

impl Default for TextPromptModal {
    fn default() -> Self {
        Self {
            open: false,
            title: String::new(),
            purpose: PromptPurpose::DocLink,
            input: ViInput::new(false, ViMode::Insert),
        }
    }
}

impl TextPromptModal {
    pub fn open_for(
        &mut self,
        title: impl Into<String>,
        placeholder: impl Into<String>,
        initial: &str,
        purpose: PromptPurpose,
    ) {
        self.open = true;
        self.title = title.into();
        self.purpose = purpose;
        self.input = ViInput::new(false, ViMode::Insert).with_placeholder(placeholder);
        if !initial.is_empty() {
            self.input.set_text(initial);
            self.input.set_mode(ViMode::Insert);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> TextPromptAction {
        if !self.open {
            return TextPromptAction::None;
        }
        if key.code == KeyCode::Esc && self.input.mode() == ViMode::Normal {
            self.open = false;
            return TextPromptAction::Cancel;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.open = false;
            return TextPromptAction::Cancel;
        }
        if key.code == KeyCode::Enter {
            let value = self.input.text().trim().to_string();
            let purpose = self.purpose.clone();
            self.open = false;
            return TextPromptAction::Submit { purpose, value };
        }
        match self.input.handle_key(key) {
            ViAction::Submit => {
                let value = self.input.text().trim().to_string();
                let purpose = self.purpose.clone();
                self.open = false;
                TextPromptAction::Submit { purpose, value }
            }
            ViAction::Escape => {
                self.open = false;
                TextPromptAction::Cancel
            }
            _ => TextPromptAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(62, 7, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(format!(" {} ", self.title))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::accent_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);
        if inner.height < 3 || inner.width < 12 {
            return None;
        }
        let input_rect = Rect::new(inner.x + 1, inner.y + 1, inner.width - 2, 1);
        let cursor = self.input.render(input_rect, buf, true);
        Paragraph::new(Line::from(Span::styled(
            "Enter: Confirm · Esc (Normal): Cancel",
            theme::dim_style(),
        )))
        .render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width - 2,
                1,
            ),
            buf,
        );
        cursor
    }
}

// ---------------------------------------------------------------------------
// Docs Revision Conflict Modal (when overlapping edits cannot auto-rebase)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAction {
    None,
    ReloadRemote,
    ForceSave,
    Cancel,
}

#[derive(Debug, Clone, Default)]
pub struct ConflictModal {
    pub open: bool,
    pub snippets: Vec<String>,
}

impl ConflictModal {
    pub fn open_with(&mut self, snippets: Vec<String>) {
        self.open = true;
        self.snippets = snippets;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ConflictAction {
        if !self.open {
            return ConflictAction::None;
        }
        match key.code {
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.open = false;
                ConflictAction::ReloadRemote
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                self.open = false;
                ConflictAction::ForceSave
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                ConflictAction::Cancel
            }
            _ => ConflictAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let h = (self.snippets.len() as u16 + 8).clamp(9, 16);
        let rect = centered_fixed_rect(66, h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(" Revision Conflict Detected ")
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::error_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        let mut lines = vec![
            Line::from(Span::styled(
                "Remote changes overlap with your local edits (targetRevisionId mismatch).",
                theme::warning_style(),
            )),
            Line::from(""),
        ];
        for s in self.snippets.iter().take(5) {
            lines.push(Line::from(vec![
                Span::styled("  • ", theme::error_style()),
                Span::styled(s.clone(), theme::text_style()),
            ]));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "[R] Reload latest remote   [F] Force-save local over latest   [Esc] Keep editing",
            theme::accent_style(),
        )));

        Paragraph::new(lines).render(
            Rect::new(
                inner.x + 1,
                inner.y,
                inner.width.saturating_sub(2),
                inner.height,
            ),
            buf,
        );
    }
}

// ---------------------------------------------------------------------------
// Actionable Google API Error Modal (403 SERVICE_DISABLED / Missing Scopes)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiErrorModalAction {
    None,
    Close,
    OpenUrl(String),
    CopyUrl(String),
    OpenLogin,
    Retry,
}

#[derive(Debug, Clone, Default)]
pub struct ApiErrorModal {
    pub open: bool,
    pub title: String,
    pub message: String,
    pub action_url: Option<String>,
    pub needs_login: bool,
    pub can_retry: bool,
}

impl ApiErrorModal {
    pub fn open_for(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        can_retry: bool,
    ) {
        let message = message.into();
        let lower = message.to_ascii_lowercase();
        let action_url = crate::api::extract_first_https_url(&message);
        let needs_login = lower.contains("insufficient")
            || lower.contains("scope")
            || lower.contains("unauthenticated")
            || lower.contains("401");
        self.open = true;
        self.title = title.into();
        self.message = message;
        self.action_url = action_url;
        self.needs_login = needs_login;
        self.can_retry = can_retry;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ApiErrorModalAction {
        if !self.open {
            return ApiErrorModalAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                ApiErrorModalAction::Close
            }
            KeyCode::Char('o') | KeyCode::Enter => {
                if let Some(url) = &self.action_url {
                    ApiErrorModalAction::OpenUrl(url.clone())
                } else if self.needs_login {
                    self.open = false;
                    ApiErrorModalAction::OpenLogin
                } else {
                    ApiErrorModalAction::None
                }
            }
            KeyCode::Char('y') => {
                if let Some(url) = &self.action_url {
                    ApiErrorModalAction::CopyUrl(url.clone())
                } else {
                    ApiErrorModalAction::CopyUrl(self.message.clone())
                }
            }
            KeyCode::Char('L') => {
                self.open = false;
                ApiErrorModalAction::OpenLogin
            }
            KeyCode::Char('r') if self.can_retry => {
                self.open = false;
                ApiErrorModalAction::Retry
            }
            _ => ApiErrorModalAction::None,
        }
    }

    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut dash_ui::terminal::HyperlinkRegistry,
    ) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(76, 15, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(format!(" {} ", self.title))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::error_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 5 || inner.width < 20 {
            return;
        }

        let mut lines = vec![Line::from(Span::styled(
            self.message.clone(),
            theme::text_style(),
        ))];
        lines.push(Line::from(""));

        if let Some(url) = &self.action_url {
            let tag = hyperlinks.register(url.clone());
            lines.push(Line::from(vec![
                Span::styled("  Enable / Console Link: ", theme::subtext_style()),
                Span::styled(
                    url.clone(),
                    theme::accent_style()
                        .add_modifier(Modifier::UNDERLINED)
                        .underline_color(tag),
                ),
            ]));
            lines.push(Line::from(""));
        }

        let mut hints = Vec::new();
        if self.action_url.is_some() {
            hints.push("[o/Enter] Open link in browser");
            hints.push("[y] Copy URL");
        }
        if self.needs_login {
            hints.push("[L] Re-authenticate (add scopes)");
        }
        if self.can_retry {
            hints.push("[r] Retry");
        }
        hints.push("[Esc] Close");

        Paragraph::new(lines)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .render(
                Rect::new(
                    inner.x + 1,
                    inner.y + 1,
                    inner.width.saturating_sub(2),
                    inner.height.saturating_sub(3),
                ),
                buf,
            );

        Paragraph::new(Line::from(Span::styled(
            hints.join("  ·  "),
            theme::accent_style(),
        )))
        .render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width.saturating_sub(2),
                1,
            ),
            buf,
        );
    }
}
