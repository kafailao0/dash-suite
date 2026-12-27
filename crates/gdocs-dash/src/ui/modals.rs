//! Dashboard & Editor modals: Create New Doc/Sheet (`n`), Snooze (`z`),
//! Text Prompt, Revision Conflict, and Actionable Google API Error.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap};

use crate::model::FileKind;
use crate::state::SnoozePreset;

// ---------------------------------------------------------------------------
// Create New Document / Spreadsheet Modal (`n` / `N`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CreateFieldFocus {
    #[default]
    Title,
    MarkdownContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateModalAction {
    None,
    Cancel,
    RequestDiscard,
    Create {
        title: String,
        kind: FileKind,
        initial_markdown: String,
    },
}

#[derive(Debug, Clone)]
pub struct CreateFileModal {
    pub open: bool,
    pub kind: FileKind,
    pub focus: CreateFieldFocus,
    pub title_input: ViInput,
    pub content_input: ViInput,
}

impl Default for CreateFileModal {
    fn default() -> Self {
        Self {
            open: false,
            kind: FileKind::Doc,
            focus: CreateFieldFocus::Title,
            title_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Enter document title..."),
            content_input: ViInput::new(true, ViMode::Insert)
                .with_placeholder("Optional initial Markdown content (Docs only)..."),
        }
    }
}

impl CreateFileModal {
    pub fn open_with_kind(&mut self, kind: FileKind) {
        self.open = true;
        self.kind = kind;
        self.focus = CreateFieldFocus::Title;
        self.title_input.clear();
        self.title_input.set_mode(ViMode::Insert);
        self.content_input.clear();
        self.content_input.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.title_input.clear();
        self.content_input.clear();
    }

    pub fn has_draft(&self) -> bool {
        !self.title_input.text().trim().is_empty() || !self.content_input.text().trim().is_empty()
    }

    fn toggle_kind(&mut self) {
        self.kind = match self.kind {
            FileKind::Doc => FileKind::Sheet,
            FileKind::Sheet => FileKind::Doc,
        };
        if self.kind == FileKind::Sheet {
            self.focus = CreateFieldFocus::Title;
        }
    }

    fn submit(&mut self) -> CreateModalAction {
        let title = self.title_input.text().trim().to_string();
        let kind = self.kind;
        let initial_markdown = if kind == FileKind::Doc {
            self.content_input.text().trim_end().to_string()
        } else {
            String::new()
        };
        self.open = false;
        CreateModalAction::Create {
            title,
            kind,
            initial_markdown,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CreateModalAction {
        if !self.open {
            return CreateModalAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // Ctrl+S submits from either field
        if ctrl && key.code == KeyCode::Char('s') {
            return self.submit();
        }
        // Tab / Ctrl+T toggles Doc/Sheet
        if key.code == KeyCode::Tab
            || key.code == KeyCode::BackTab
            || (ctrl && key.code == KeyCode::Char('t'))
        {
            self.toggle_kind();
            return CreateModalAction::None;
        }
        // Down / Up or Ctrl+J / Ctrl+K switches between Title and Initial Markdown Content for Docs
        if self.kind == FileKind::Doc {
            if (key.code == KeyCode::Down && self.focus == CreateFieldFocus::Title)
                || (ctrl && key.code == KeyCode::Char('j'))
            {
                self.focus = CreateFieldFocus::MarkdownContent;
                self.content_input.set_mode(ViMode::Insert);
                return CreateModalAction::None;
            }
            if (key.code == KeyCode::Up
                && self.focus == CreateFieldFocus::MarkdownContent
                && self.content_input.cursor().0 == 0)
                || (ctrl && key.code == KeyCode::Char('k'))
            {
                self.focus = CreateFieldFocus::Title;
                self.title_input.set_mode(ViMode::Insert);
                return CreateModalAction::None;
            }
        }

        if ctrl && key.code == KeyCode::Char('c') {
            if self.has_draft() {
                return CreateModalAction::RequestDiscard;
            }
            self.open = false;
            return CreateModalAction::Cancel;
        }

        match self.focus {
            CreateFieldFocus::Title => {
                if key.code == KeyCode::Esc && self.title_input.mode() == ViMode::Normal {
                    if self.has_draft() {
                        return CreateModalAction::RequestDiscard;
                    }
                    self.open = false;
                    return CreateModalAction::Cancel;
                }
                if key.code == KeyCode::Enter {
                    return self.submit();
                }
                match self.title_input.handle_key(key) {
                    ViAction::Submit => self.submit(),
                    ViAction::Escape => {
                        if self.has_draft() {
                            CreateModalAction::RequestDiscard
                        } else {
                            self.open = false;
                            CreateModalAction::Cancel
                        }
                    }
                    _ => CreateModalAction::None,
                }
            }
            CreateFieldFocus::MarkdownContent => {
                if key.code == KeyCode::Esc && self.content_input.mode() == ViMode::Normal {
                    if self.has_draft() {
                        return CreateModalAction::RequestDiscard;
                    }
                    self.open = false;
                    return CreateModalAction::Cancel;
                }
                match self.content_input.handle_key(key) {
                    ViAction::Escape => {
                        if self.has_draft() {
                            CreateModalAction::RequestDiscard
                        } else {
                            self.open = false;
                            CreateModalAction::Cancel
                        }
                    }
                    _ => CreateModalAction::None,
                }
            }
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let modal_h = if self.kind == FileKind::Doc { 17 } else { 10 };
        let rect = centered_fixed_rect(68, modal_h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " New Google Workspace File ",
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

        if inner.height < 6 || inner.width < 24 {
            return None;
        }

        let doc_style = if self.kind == FileKind::Doc {
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_SAPPHIRE)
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
            Span::styled(" \u{f0219} Google Doc ", doc_style),
            Span::raw("  "),
            Span::styled(" \u{f021b} Google Sheet ", sheet_style),
            Span::styled("  (Tab / Ctrl+T)", theme::dim_style()),
        ]);
        Paragraph::new(type_line).render(Rect::new(inner.x + 1, inner.y, inner.width - 2, 1), buf);

        let title_focused = self.focus == CreateFieldFocus::Title;
        let title_lbl = Line::from(vec![
            Span::styled(
                if title_focused { "▶ " } else { "  " },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Title:",
                if title_focused {
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::subtext_style()
                },
            ),
        ]);
        Paragraph::new(title_lbl)
            .render(Rect::new(inner.x + 1, inner.y + 2, inner.width - 2, 1), buf);

        let title_rect = Rect::new(inner.x + 3, inner.y + 3, inner.width.saturating_sub(4), 1);
        let mut cursor = self.title_input.render(title_rect, buf, title_focused);

        if self.kind == FileKind::Doc && inner.height >= 12 {
            let content_focused = self.focus == CreateFieldFocus::MarkdownContent;
            let content_lbl = Line::from(vec![
                Span::styled(
                    if content_focused { "▶ " } else { "  " },
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Initial Markdown Content (optional):",
                    if content_focused {
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        theme::subtext_style()
                    },
                ),
            ]);
            Paragraph::new(content_lbl)
                .render(Rect::new(inner.x + 1, inner.y + 5, inner.width - 2, 1), buf);

            let box_h = inner.height.saturating_sub(8).max(3);
            let box_rect = Rect::new(
                inner.x + 2,
                inner.y + 6,
                inner.width.saturating_sub(4),
                box_h,
            );
            let content_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(if content_focused {
                    theme::focused_border_style()
                } else {
                    theme::border_style()
                })
                .style(Style::default().bg(Color::Reset));
            let content_inner = content_block.inner(box_rect);
            content_block.render(box_rect, buf);
            let c_cur = self
                .content_input
                .render(content_inner, buf, content_focused);
            if content_focused {
                cursor = c_cur;
            }
        }

        let hint = if self.kind == FileKind::Doc {
            "Ctrl+S / Enter(Title): Create · ↑/↓: Field · Tab/Ctrl+T: Doc/Sheet · Esc: Cancel"
        } else {
            "Ctrl+S / Enter: Create · Tab/Ctrl+T: Doc/Sheet · Esc: Cancel"
        };
        Paragraph::new(Line::from(Span::styled(hint, theme::dim_style()))).render(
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
// Snooze Modal (`z`) — 1..6 (1d..360d) + z (Indefinite) + u (wake toggle)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnoozeModalAction {
    None,
    Cancel,
    Snooze {
        preset: SnoozePreset,
        wake_on_updates: bool,
    },
    Unsnooze,
}

#[derive(Debug, Clone, Default)]
pub struct SnoozeModal {
    pub open: bool,
    pub target_label: String,
    pub is_currently_snoozed: bool,
    pub do_not_wake_on_updates: bool,
    pub cursor: usize,
}

impl SnoozeModal {
    pub fn open_for(&mut self, target_label: impl Into<String>, is_currently_snoozed: bool) {
        self.open = true;
        self.target_label = target_label.into();
        self.is_currently_snoozed = is_currently_snoozed;
        self.do_not_wake_on_updates = false;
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
        let wake_on_updates = !self.do_not_wake_on_updates;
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
            KeyCode::Char('u') => {
                self.do_not_wake_on_updates = !self.do_not_wake_on_updates;
                SnoozeModalAction::None
            }
            KeyCode::Char('1') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::OneDay,
                    wake_on_updates,
                }
            }
            KeyCode::Char('2') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::ThreeDays,
                    wake_on_updates,
                }
            }
            KeyCode::Char('3') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::SevenDays,
                    wake_on_updates,
                }
            }
            KeyCode::Char('4') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::ThirtyDays,
                    wake_on_updates,
                }
            }
            KeyCode::Char('5') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::OneHundredTwentyDays,
                    wake_on_updates,
                }
            }
            KeyCode::Char('6') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::ThreeHundredSixtyDays,
                    wake_on_updates,
                }
            }
            KeyCode::Char('z') => {
                self.open = false;
                SnoozeModalAction::Snooze {
                    preset: SnoozePreset::Indefinite,
                    wake_on_updates,
                }
            }
            KeyCode::Char('x') if self.is_currently_snoozed => {
                self.open = false;
                SnoozeModalAction::Unsnooze
            }
            KeyCode::Enter => {
                self.open = false;
                if let Some(&preset) = SnoozePreset::ALL.get(self.cursor) {
                    SnoozeModalAction::Snooze {
                        preset,
                        wake_on_updates,
                    }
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
        let height = 9 + self.option_count() as u16;
        let rect = centered_fixed_rect(56, height, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " \u{f017} Snooze ",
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

        if inner.height < 6 || inner.width < 20 {
            return;
        }

        let header = Line::from(vec![
            Span::styled("Target: ", theme::dim_style()),
            Span::styled(
                self.target_label.clone(),
                theme::text_style().add_modifier(Modifier::BOLD),
            ),
        ]);
        Paragraph::new(header).render(Rect::new(inner.x + 1, inner.y, inner.width - 2, 1), buf);

        let mut row_y = inner.y + 2;
        for (idx, preset) in SnoozePreset::ALL.iter().enumerate() {
            let selected = self.cursor == idx;
            let bg = if selected {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            let style = if selected {
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::text_style().bg(bg)
            };
            let line = Line::from(vec![
                Span::styled(
                    if selected { "▶ " } else { "  " },
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("[{}] ", preset.hotkey()),
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(preset.label(), style),
            ]);
            Paragraph::new(line)
                .style(Style::default().bg(bg))
                .render(Rect::new(inner.x + 1, row_y, inner.width - 2, 1), buf);
            row_y += 1;
        }

        if self.is_currently_snoozed {
            let idx = SnoozePreset::ALL.len();
            let selected = self.cursor == idx;
            let bg = if selected {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            let line = Line::from(vec![
                Span::styled(
                    if selected { "▶ " } else { "  " },
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("[x] ", theme::success_style().bg(bg)),
                Span::styled("Unsnooze now", theme::text_style().bg(bg)),
            ]);
            Paragraph::new(line)
                .style(Style::default().bg(bg))
                .render(Rect::new(inner.x + 1, row_y, inner.width - 2, 1), buf);
            row_y += 1;
        }

        // `[ ] Do not wake on updates` toggle (`u`)
        row_y += 1;
        if row_y < inner.y + inner.height.saturating_sub(1) {
            let checkbox = if self.do_not_wake_on_updates {
                "[x]"
            } else {
                "[ ]"
            };
            let cb_color = if self.do_not_wake_on_updates {
                theme::MOCHA_PEACH
            } else {
                theme::MOCHA_SUBTEXT0
            };
            let toggle_line = Line::from(vec![
                Span::styled(
                    "  [u] ",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{checkbox} "),
                    Style::default().fg(cb_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled("Do not wake on updates", theme::text_style()),
            ]);
            Paragraph::new(toggle_line)
                .render(Rect::new(inner.x + 1, row_y, inner.width - 2, 1), buf);
        }

        let hint = Line::from(Span::styled(
            "1-6 / z(∞) / Enter: Snooze · u: Wake toggle · Esc: Cancel",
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
    SheetRenameTab { sheet_id: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextPromptAction {
    None,
    Cancel,
    RequestDiscard,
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
    pub initial_value: String,
    pub input: ViInput,
}

impl Default for TextPromptModal {
    fn default() -> Self {
        Self {
            open: false,
            title: String::new(),
            purpose: PromptPurpose::DocLink,
            initial_value: String::new(),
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
        self.initial_value = initial.to_string();
        self.input = ViInput::new(false, ViMode::Insert).with_placeholder(placeholder);
        if !initial.is_empty() {
            self.input.set_text(initial);
            self.input.set_mode(ViMode::Insert);
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.input.clear();
    }

    pub fn has_draft(&self) -> bool {
        let cur = self.input.text();
        !cur.trim().is_empty() && cur != self.initial_value
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> TextPromptAction {
        if !self.open {
            return TextPromptAction::None;
        }
        if key.code == KeyCode::Esc && self.input.mode() == ViMode::Normal {
            if self.has_draft() {
                return TextPromptAction::RequestDiscard;
            }
            self.open = false;
            return TextPromptAction::Cancel;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if self.has_draft() {
                return TextPromptAction::RequestDiscard;
            }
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
                if self.has_draft() {
                    TextPromptAction::RequestDiscard
                } else {
                    self.open = false;
                    TextPromptAction::Cancel
                }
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
            .title(Span::styled(
                format!(" {} ", self.title),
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
            .title(Span::styled(
                " Revision Conflict Detected ",
                Style::default()
                    .fg(theme::MOCHA_RED)
                    .add_modifier(Modifier::BOLD),
            ))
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
            Style::default().fg(theme::MOCHA_BLUE),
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
            .title(Span::styled(
                format!(" {} ", self.title),
                Style::default()
                    .fg(theme::MOCHA_RED)
                    .add_modifier(Modifier::BOLD),
            ))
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
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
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
            hints.push("[L] Re-authenticate");
        }
        if self.can_retry {
            hints.push("[r] Retry");
        }
        hints.push("[Esc] Close");

        lines.push(Line::from(Span::styled(
            hints.join("  ·  "),
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        )));

        Paragraph::new(lines).wrap(Wrap { trim: false }).render(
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
// 2-Field Hyperlink Modal (`Ctrl+K` in Insert / Visual)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HyperlinkFieldFocus {
    #[default]
    Text,
    Url,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HyperlinkModalAction {
    None,
    Cancel,
    RequestDiscard,
    Submit {
        start_p: usize,
        start_c: usize,
        end_p: usize,
        end_c: usize,
        text: String,
        url: String,
    },
}

#[derive(Debug, Clone)]
pub struct HyperlinkModal {
    pub open: bool,
    pub focus: HyperlinkFieldFocus,
    pub text_input: ViInput,
    pub url_input: ViInput,
    pub start_p: usize,
    pub start_c: usize,
    pub end_p: usize,
    pub end_c: usize,
    initial_text: String,
    initial_url: String,
}

impl Default for HyperlinkModal {
    fn default() -> Self {
        Self {
            open: false,
            focus: HyperlinkFieldFocus::Url,
            text_input: ViInput::new(false, ViMode::Insert).with_placeholder("Display text..."),
            url_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("https://... (empty to remove link)"),
            start_p: 0,
            start_c: 0,
            end_p: 0,
            end_c: 0,
            initial_text: String::new(),
            initial_url: String::new(),
        }
    }
}

impl HyperlinkModal {
    #[allow(clippy::too_many_arguments)]
    pub fn open_for(
        &mut self,
        initial_text: &str,
        initial_url: &str,
        start_p: usize,
        start_c: usize,
        end_p: usize,
        end_c: usize,
    ) {
        self.open = true;
        self.start_p = start_p;
        self.start_c = start_c;
        self.end_p = end_p;
        self.end_c = end_c;
        self.initial_text = initial_text.to_string();
        self.initial_url = initial_url.to_string();
        self.text_input.set_text(initial_text);
        self.text_input.set_mode(ViMode::Insert);
        self.url_input.set_text(initial_url);
        self.url_input.set_mode(ViMode::Insert);
        // Focus URL first when display text is already pre-filled!
        self.focus = if initial_text.is_empty() {
            HyperlinkFieldFocus::Text
        } else {
            HyperlinkFieldFocus::Url
        };
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn has_changes(&self) -> bool {
        self.text_input.text() != self.initial_text || self.url_input.text() != self.initial_url
    }

    fn submit(&mut self) -> HyperlinkModalAction {
        self.open = false;
        HyperlinkModalAction::Submit {
            start_p: self.start_p,
            start_c: self.start_c,
            end_p: self.end_p,
            end_c: self.end_c,
            text: self.text_input.text().trim().to_string(),
            url: self.url_input.text().trim().to_string(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> HyperlinkModalAction {
        if !self.open {
            return HyperlinkModalAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('s') {
            return self.submit();
        }
        if key.code == KeyCode::Tab
            || key.code == KeyCode::BackTab
            || key.code == KeyCode::Up
            || key.code == KeyCode::Down
        {
            self.focus = match self.focus {
                HyperlinkFieldFocus::Text => HyperlinkFieldFocus::Url,
                HyperlinkFieldFocus::Url => HyperlinkFieldFocus::Text,
            };
            return HyperlinkModalAction::None;
        }
        if key.code == KeyCode::Enter {
            return self.submit();
        }
        if ctrl && key.code == KeyCode::Char('c') {
            if self.has_changes() {
                return HyperlinkModalAction::RequestDiscard;
            }
            self.open = false;
            return HyperlinkModalAction::Cancel;
        }
        let active = match self.focus {
            HyperlinkFieldFocus::Text => &mut self.text_input,
            HyperlinkFieldFocus::Url => &mut self.url_input,
        };
        if key.code == KeyCode::Esc && active.mode() == ViMode::Normal {
            if self.has_changes() {
                return HyperlinkModalAction::RequestDiscard;
            }
            self.open = false;
            return HyperlinkModalAction::Cancel;
        }
        match active.handle_key(key) {
            ViAction::Submit => self.submit(),
            ViAction::Escape => {
                if self.has_changes() {
                    HyperlinkModalAction::RequestDiscard
                } else {
                    self.open = false;
                    HyperlinkModalAction::Cancel
                }
            }
            _ => HyperlinkModalAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(66, 10, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " \u{f0339} Edit Hyperlink ",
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
        if inner.height < 6 || inner.width < 24 {
            return None;
        }

        let t_foc = self.focus == HyperlinkFieldFocus::Text;
        let u_foc = self.focus == HyperlinkFieldFocus::Url;

        Paragraph::new(Line::from(vec![
            Span::styled(
                if t_foc { "▶ " } else { "  " },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Text:",
                if t_foc {
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::subtext_style()
                },
            ),
        ]))
        .render(Rect::new(inner.x + 1, inner.y, inner.width - 2, 1), buf);
        let t_cur = self.text_input.render(
            Rect::new(inner.x + 3, inner.y + 1, inner.width.saturating_sub(4), 1),
            buf,
            t_foc,
        );

        Paragraph::new(Line::from(vec![
            Span::styled(
                if u_foc { "▶ " } else { "  " },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "URL:",
                if u_foc {
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::subtext_style()
                },
            ),
            Span::styled("  (clear URL to remove link)", theme::dim_style()),
        ]))
        .render(Rect::new(inner.x + 1, inner.y + 3, inner.width - 2, 1), buf);
        let u_cur = self.url_input.render(
            Rect::new(inner.x + 3, inner.y + 4, inner.width.saturating_sub(4), 1),
            buf,
            u_foc,
        );

        Paragraph::new(Line::from(Span::styled(
            "Enter: Apply · Tab/↑/↓: Switch Field · Esc: Cancel",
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

        if t_foc {
            t_cur
        } else {
            u_cur
        }
    }
}

// ---------------------------------------------------------------------------
// Contextual 1-Key Table Menu Modal (`t` in EDIT · NORMAL inside a table)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableMenuAction {
    None,
    Close,
    InsertRowBelow,
    InsertRowAbove,
    DeleteRow,
    InsertColRight,
    InsertColLeft,
    DeleteCol,
    MergeRight,
    MergeDown,
    Unmerge,
}

#[derive(Debug, Clone, Default)]
pub struct TableMenuModal {
    pub open: bool,
    pub table_block_idx: usize,
    pub table_start_index: i64,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
}

impl TableMenuModal {
    pub fn open_for(
        &mut self,
        table_block_idx: usize,
        table_start_index: i64,
        row: usize,
        col: usize,
        row_span: usize,
        col_span: usize,
    ) {
        self.open = true;
        self.table_block_idx = table_block_idx;
        self.table_start_index = table_start_index;
        self.row = row;
        self.col = col;
        self.row_span = row_span.max(1);
        self.col_span = col_span.max(1);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> TableMenuAction {
        if !self.open {
            return TableMenuAction::None;
        }
        let act = match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('t') => TableMenuAction::Close,
            KeyCode::Char('r') => TableMenuAction::InsertRowBelow,
            KeyCode::Char('R') => TableMenuAction::InsertRowAbove,
            KeyCode::Char('x') => TableMenuAction::DeleteRow,
            KeyCode::Char('c') => TableMenuAction::InsertColRight,
            KeyCode::Char('C') => TableMenuAction::InsertColLeft,
            KeyCode::Char('X') => TableMenuAction::DeleteCol,
            KeyCode::Char('m') => TableMenuAction::MergeRight,
            KeyCode::Char('M') => TableMenuAction::MergeDown,
            KeyCode::Char('u') => TableMenuAction::Unmerge,
            _ => return TableMenuAction::None,
        };
        self.open = false;
        act
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(50, 14, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                format!(" Table Actions (R{}C{}) ", self.row + 1, self.col + 1),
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
        if inner.height < 8 || inner.width < 24 {
            return;
        }

        let entries = [
            ("r", "Insert row below", theme::MOCHA_GREEN),
            ("R", "Insert row above", theme::MOCHA_GREEN),
            ("x", "Delete current row", theme::MOCHA_RED),
            ("c", "Insert column right", theme::MOCHA_SAPPHIRE),
            ("C", "Insert column left", theme::MOCHA_SAPPHIRE),
            ("X", "Delete current column", theme::MOCHA_RED),
            ("m", "Merge with right cell", theme::MOCHA_MAUVE),
            ("M", "Merge with cell below", theme::MOCHA_MAUVE),
            ("u", "Unmerge cell", theme::MOCHA_PEACH),
        ];

        let mut lines: Vec<Line<'static>> = entries
            .iter()
            .map(|(k, label, col)| {
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        format!("[{k}]"),
                        Style::default().fg(*col).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled((*label).to_string(), theme::text_style()),
                ])
            })
            .collect();
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  Tip: Visual-select cells + [t] to merge rectangle · Esc Close",
            theme::dim_style(),
        )));

        Paragraph::new(lines).render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Insert Table (Rows × Cols) Modal (`t` in EDIT · NORMAL outside a table)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertTableModalAction {
    None,
    Cancel,
    Insert { rows: usize, cols: usize },
}

#[derive(Debug, Clone)]
pub struct InsertTableModal {
    pub open: bool,
    pub rows: usize,
    pub cols: usize,
    /// 0 = rows, 1 = cols
    pub selected: usize,
}

impl Default for InsertTableModal {
    fn default() -> Self {
        Self {
            open: false,
            rows: 3,
            cols: 3,
            selected: 0,
        }
    }
}

impl InsertTableModal {
    pub fn open_default(&mut self) {
        self.open = true;
        self.rows = 3;
        self.cols = 3;
        self.selected = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> InsertTableModalAction {
        if !self.open {
            return InsertTableModalAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                InsertTableModalAction::Cancel
            }
            KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Char('j')
            | KeyCode::Char('k') => {
                self.selected = 1 - self.selected;
                InsertTableModalAction::None
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('-') => {
                if self.selected == 0 {
                    self.rows = self.rows.saturating_sub(1).max(1);
                } else {
                    self.cols = self.cols.saturating_sub(1).max(1);
                }
                InsertTableModalAction::None
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('+') | KeyCode::Char('=') => {
                if self.selected == 0 {
                    self.rows = (self.rows + 1).min(20);
                } else {
                    self.cols = (self.cols + 1).min(12);
                }
                InsertTableModalAction::None
            }
            KeyCode::Char(d @ '1'..='9') => {
                let v = (d as u8 - b'0') as usize;
                if self.selected == 0 {
                    self.rows = v;
                } else {
                    self.cols = v;
                }
                InsertTableModalAction::None
            }
            KeyCode::Enter => {
                self.open = false;
                InsertTableModalAction::Insert {
                    rows: self.rows,
                    cols: self.cols,
                }
            }
            _ => InsertTableModalAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(44, 9, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " Insert Table ",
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
        if inner.height < 5 || inner.width < 24 {
            return;
        }

        let mk_row = |label: &str, val: usize, active: bool| -> Line<'static> {
            let st = if active {
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::text_style()
            };
            Line::from(vec![
                Span::styled(if active { "  ▶ " } else { "    " }, st),
                Span::styled(format!("{label:<10}"), st),
                Span::styled(" ◀ ", theme::dim_style()),
                Span::styled(
                    format!(" {val:>2} "),
                    Style::default()
                        .fg(if active {
                            theme::MOCHA_CRUST
                        } else {
                            theme::MOCHA_TEXT
                        })
                        .bg(if active {
                            theme::MOCHA_BLUE
                        } else {
                            theme::MOCHA_SURFACE0
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ▶ ", theme::dim_style()),
            ])
        };

        let lines = vec![
            Line::from(""),
            mk_row("Rows:", self.rows, self.selected == 0),
            mk_row("Columns:", self.cols, self.selected == 1),
            Line::from(""),
            Line::from(Span::styled(
                "  h/l/1-9: Size · Tab/j/k: Field · Enter: Insert",
                theme::dim_style(),
            )),
        ];
        Paragraph::new(lines).render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Searchable Worksheet Tabs Modal (`o` on SheetPage)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SheetTabEntry {
    pub idx: usize,
    pub sheet_id: i64,
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetTabsModalAction {
    None,
    Close,
    Switch(usize),
    AddTab,
    RenameTab {
        sheet_id: i64,
        current_title: String,
    },
    RequestDeleteTab {
        sheet_id: i64,
        title: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SheetTabsModal {
    pub open: bool,
    pub entries: Vec<SheetTabEntry>,
    pub current_idx: usize,
    pub cursor: usize,
    pub search_active: bool,
    pub query: String,
}

impl SheetTabsModal {
    pub fn open_with(&mut self, entries: Vec<SheetTabEntry>, current_idx: usize) {
        self.open = true;
        self.entries = entries;
        self.current_idx = current_idx;
        self.cursor = current_idx.min(self.entries.len().saturating_sub(1));
        self.search_active = false;
        self.query.clear();
    }

    fn filtered(&self) -> Vec<&SheetTabEntry> {
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            self.entries.iter().collect()
        } else {
            self.entries
                .iter()
                .filter(|e| e.title.to_ascii_lowercase().contains(&q))
                .collect()
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SheetTabsModalAction {
        if !self.open {
            return SheetTabsModalAction::None;
        }
        if self.search_active {
            match key.code {
                KeyCode::Esc => {
                    self.search_active = false;
                    self.query.clear();
                    self.cursor = 0;
                }
                KeyCode::Enter => {
                    self.search_active = false;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.cursor = 0;
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.push(c);
                    self.cursor = 0;
                }
                _ => {}
            }
            return SheetTabsModalAction::None;
        }

        let vis = self.filtered();
        let len = vis.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('o') => {
                self.open = false;
                SheetTabsModalAction::Close
            }
            KeyCode::Char('/') => {
                self.search_active = true;
                SheetTabsModalAction::None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.cursor = (self.cursor + 1).min(len - 1);
                }
                SheetTabsModalAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                SheetTabsModalAction::None
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.cursor = 0;
                SheetTabsModalAction::None
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.cursor = len.saturating_sub(1);
                SheetTabsModalAction::None
            }
            KeyCode::Enter => {
                if let Some(e) = vis.get(self.cursor) {
                    let idx = e.idx;
                    self.open = false;
                    SheetTabsModalAction::Switch(idx)
                } else {
                    SheetTabsModalAction::None
                }
            }
            KeyCode::Char('a') => {
                self.open = false;
                SheetTabsModalAction::AddTab
            }
            KeyCode::Char('r') => {
                if let Some(e) = vis.get(self.cursor) {
                    let sid = e.sheet_id;
                    let title = e.title.clone();
                    self.open = false;
                    SheetTabsModalAction::RenameTab {
                        sheet_id: sid,
                        current_title: title,
                    }
                } else {
                    SheetTabsModalAction::None
                }
            }
            KeyCode::Char('x') => {
                if let Some(e) = vis.get(self.cursor) {
                    let sid = e.sheet_id;
                    let title = e.title.clone();
                    self.open = false;
                    SheetTabsModalAction::RequestDeleteTab {
                        sheet_id: sid,
                        title,
                    }
                } else {
                    SheetTabsModalAction::None
                }
            }
            _ => SheetTabsModalAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(64, 18, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                format!(" \u{f021b} Worksheet Tabs ({}) ", self.entries.len()),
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
        if inner.height < 5 || inner.width < 24 {
            return;
        }

        let vis = self.filtered();
        let list_h = usize::from(inner.height.saturating_sub(3));
        let start = if self.cursor >= list_h && list_h > 0 {
            self.cursor + 1 - list_h
        } else {
            0
        };

        let mut lines = Vec::new();
        if self.search_active || !self.query.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("  / ", Style::default().fg(theme::MOCHA_YELLOW)),
                Span::styled(self.query.clone(), theme::text_style()),
                if self.search_active {
                    Span::styled("█", Style::default().fg(theme::MOCHA_BLUE))
                } else {
                    Span::raw("")
                },
            ]));
        } else {
            lines.push(Line::from(Span::styled(
                "  Press / to filter tabs",
                theme::dim_style(),
            )));
        }

        for (vi, e) in vis.iter().enumerate().skip(start).take(list_h) {
            let sel = vi == self.cursor;
            let row_bg = if sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            let mut spans = vec![
                Span::styled(
                    if sel { " ▶ " } else { "   " },
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{}: {}", e.idx + 1, e.title),
                    if sel {
                        Style::default()
                            .fg(theme::MOCHA_TEXT)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        theme::text_style().bg(row_bg)
                    },
                ),
            ];
            if e.idx == self.current_idx {
                spans.push(Span::styled(
                    " (current)",
                    Style::default().fg(theme::MOCHA_GREEN).bg(row_bg),
                ));
            }
            if e.hidden {
                spans.push(Span::styled(
                    " [hidden]",
                    Style::default().fg(theme::MOCHA_OVERLAY1).bg(row_bg),
                ));
            }
            spans.push(Span::styled(
                format!("  {}×{}", e.cols, e.rows),
                theme::dim_style().bg(row_bg),
            ));
            lines.push(Line::from(spans));
        }

        Paragraph::new(lines).render(
            Rect::new(
                inner.x,
                inner.y,
                inner.width,
                inner.height.saturating_sub(1),
            ),
            buf,
        );
        Paragraph::new(Line::from(Span::styled(
            "Enter Switch · / Search · a Add · r Rename · x Delete · Esc Close",
            theme::dim_style(),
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

// ---------------------------------------------------------------------------
// Dropdown Picker Modal (`Enter` on a ONE_OF_LIST cell in Editing mode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropdownPickerAction {
    None,
    Cancel,
    Select {
        row: usize,
        col: usize,
        value: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct DropdownPickerModal {
    pub open: bool,
    pub row: usize,
    pub col: usize,
    pub options: Vec<String>,
    pub current_value: String,
    pub cursor: usize,
}

impl DropdownPickerModal {
    pub fn open_for(&mut self, row: usize, col: usize, options: Vec<String>, current: &str) {
        self.open = true;
        self.row = row;
        self.col = col;
        self.current_value = current.to_string();
        self.cursor = options
            .iter()
            .position(|o| o.eq_ignore_ascii_case(current))
            .unwrap_or(0);
        self.options = options;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DropdownPickerAction {
        if !self.open {
            return DropdownPickerAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                DropdownPickerAction::Cancel
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.options.is_empty() {
                    self.cursor = (self.cursor + 1) % self.options.len();
                }
                DropdownPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if !self.options.is_empty() {
                    self.cursor = (self.cursor + self.options.len() - 1) % self.options.len();
                }
                DropdownPickerAction::None
            }
            KeyCode::Char(d @ '1'..='9') => {
                let idx = (d as u8 - b'1') as usize;
                if let Some(val) = self.options.get(idx).cloned() {
                    self.open = false;
                    DropdownPickerAction::Select {
                        row: self.row,
                        col: self.col,
                        value: val,
                    }
                } else {
                    DropdownPickerAction::None
                }
            }
            KeyCode::Enter => {
                if let Some(val) = self.options.get(self.cursor).cloned() {
                    self.open = false;
                    DropdownPickerAction::Select {
                        row: self.row,
                        col: self.col,
                        value: val,
                    }
                } else {
                    self.open = false;
                    DropdownPickerAction::Cancel
                }
            }
            _ => DropdownPickerAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let h = (self.options.len() as u16 + 4).clamp(6, 16);
        let rect = centered_fixed_rect(48, h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " ▾ Choose Dropdown Value ",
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
        if inner.height < 3 || inner.width < 16 {
            return;
        }

        let vis_h = usize::from(inner.height.saturating_sub(1));
        let start = if self.cursor >= vis_h && vis_h > 0 {
            self.cursor + 1 - vis_h
        } else {
            0
        };
        let mut lines = Vec::new();
        for (i, opt) in self.options.iter().enumerate().skip(start).take(vis_h) {
            let sel = i == self.cursor;
            let bg = if sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            let hotkey = if i < 9 {
                format!("[{}] ", i + 1)
            } else {
                "    ".to_string()
            };
            let cur_mark = if opt.eq_ignore_ascii_case(&self.current_value) {
                " \u{f00c}"
            } else {
                ""
            };
            let pill_bg = crate::ui::sheet_page::dropdown_semantic_color(opt);
            lines.push(Line::from(vec![
                Span::styled(
                    if sel { " ▶ " } else { "   " },
                    Style::default().fg(theme::MOCHA_BLUE).bg(bg),
                ),
                Span::styled(
                    hotkey,
                    Style::default()
                        .fg(theme::MOCHA_PEACH)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    crate::ui::dashboard::PILL_LEFT,
                    Style::default().fg(pill_bg).bg(bg),
                ),
                Span::styled(
                    format!("▾ {opt}"),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(pill_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    crate::ui::dashboard::PILL_RIGHT,
                    Style::default().fg(pill_bg).bg(bg),
                ),
                Span::styled(cur_mark, Style::default().fg(theme::MOCHA_GREEN).bg(bg)),
            ]));
        }
        Paragraph::new(lines).render(
            Rect::new(
                inner.x,
                inner.y,
                inner.width,
                inner.height.saturating_sub(1),
            ),
            buf,
        );
        Paragraph::new(Line::from(Span::styled(
            " 1-9 / Enter: Select · j/k: Move · Esc: Cancel",
            theme::dim_style(),
        )))
        .render(
            Rect::new(
                inner.x,
                inner.y + inner.height.saturating_sub(1),
                inner.width,
                1,
            ),
            buf,
        );
    }
}

// ---------------------------------------------------------------------------
// Sheet Format Menu Modal (`b` / `B` in Editing mode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum SheetFormatAction {
    None,
    Close,
    ToggleBold,
    ToggleItalic,
    ToggleStrike,
    Align(&'static str),
    ToggleWrap,
    SetFill(Option<crate::model::doc::RgbColor>),
}

#[derive(Debug, Clone, Default)]
pub struct SheetFormatMenuModal {
    pub open: bool,
}

impl SheetFormatMenuModal {
    pub fn open_menu(&mut self) {
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SheetFormatAction {
        if !self.open {
            return SheetFormatAction::None;
        }
        use crate::model::doc::RgbColor;
        let act = match key.code {
            KeyCode::Esc | KeyCode::Char('q') => SheetFormatAction::Close,
            KeyCode::Char('b') => SheetFormatAction::ToggleBold,
            KeyCode::Char('i') => SheetFormatAction::ToggleItalic,
            KeyCode::Char('s') => SheetFormatAction::ToggleStrike,
            KeyCode::Char('l') => SheetFormatAction::Align("LEFT"),
            KeyCode::Char('c') => SheetFormatAction::Align("CENTER"),
            KeyCode::Char('r') => SheetFormatAction::Align("RIGHT"),
            KeyCode::Char('w') => SheetFormatAction::ToggleWrap,
            KeyCode::Char('0') => SheetFormatAction::SetFill(None),
            // 1-6 soft dark-friendly fill swatches (stored as standard Sheets RGB)
            KeyCode::Char('1') => SheetFormatAction::SetFill(Some(RgbColor {
                red: 0.81,
                green: 0.89,
                blue: 0.95,
            })), // Blue
            KeyCode::Char('2') => SheetFormatAction::SetFill(Some(RgbColor {
                red: 0.85,
                green: 0.92,
                blue: 0.83,
            })), // Green
            KeyCode::Char('3') => SheetFormatAction::SetFill(Some(RgbColor {
                red: 1.0,
                green: 0.95,
                blue: 0.80,
            })), // Yellow
            KeyCode::Char('4') => SheetFormatAction::SetFill(Some(RgbColor {
                red: 0.96,
                green: 0.80,
                blue: 0.80,
            })), // Red
            KeyCode::Char('5') => SheetFormatAction::SetFill(Some(RgbColor {
                red: 0.85,
                green: 0.82,
                blue: 0.91,
            })), // Mauve
            KeyCode::Char('6') => SheetFormatAction::SetFill(Some(RgbColor {
                red: 0.88,
                green: 0.89,
                blue: 0.91,
            })), // Gray
            _ => return SheetFormatAction::None,
        };
        self.open = false;
        act
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(54, 15, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " Cell Formatting ",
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
        if inner.height < 10 || inner.width < 28 {
            return;
        }

        let lines = vec![
            Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    "[b]",
                    Style::default()
                        .fg(theme::MOCHA_PEACH)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Bold    ", theme::text_style()),
                Span::styled(
                    "[i]",
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Italic    ", theme::text_style()),
                Span::styled(
                    "[s]",
                    Style::default()
                        .fg(theme::MOCHA_RED)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Strikethrough", theme::text_style()),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    "[l]",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Left    ", theme::text_style()),
                Span::styled(
                    "[c]",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Center    ", theme::text_style()),
                Span::styled(
                    "[r]",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Right", theme::text_style()),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    "[w]",
                    Style::default()
                        .fg(theme::MOCHA_TEAL)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Toggle Wrap / Overflow", theme::text_style()),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                "  Fill Swatches:",
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT1)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    " 1 Blue ",
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_BLUE),
                ),
                Span::raw(" "),
                Span::styled(
                    " 2 Green ",
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_GREEN),
                ),
                Span::raw(" "),
                Span::styled(
                    " 3 Yellow ",
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_YELLOW),
                ),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    " 4 Red  ",
                    Style::default().fg(theme::MOCHA_CRUST).bg(theme::MOCHA_RED),
                ),
                Span::raw(" "),
                Span::styled(
                    " 5 Mauve ",
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_MAUVE),
                ),
                Span::raw(" "),
                Span::styled(
                    " 6 Gray   ",
                    Style::default()
                        .fg(theme::MOCHA_TEXT)
                        .bg(theme::MOCHA_SURFACE1),
                ),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    "[0]",
                    Style::default()
                        .fg(theme::MOCHA_OVERLAY2)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Clear Fill", theme::text_style()),
            ]),
            Line::from(""),
            Line::from(Span::styled("  Esc: Close", theme::dim_style())),
        ];
        Paragraph::new(lines).render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Unified Sheet Table Menu Modal (`t` in Editing mode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetTableMenuAction {
    None,
    Close,
    InsertRowBelow,
    InsertRowAbove,
    DeleteRow,
    InsertColRight,
    InsertColLeft,
    DeleteCol,
    Merge,
    Unmerge,
    SortAsc,
    SortDesc,
    FreezeRows,
    FreezeCols,
}

#[derive(Debug, Clone, Default)]
pub struct SheetTableMenuModal {
    pub open: bool,
}

impl SheetTableMenuModal {
    pub fn open_menu(&mut self) {
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SheetTableMenuAction {
        if !self.open {
            return SheetTableMenuAction::None;
        }
        let act = match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('t') => SheetTableMenuAction::Close,
            KeyCode::Char('r') => SheetTableMenuAction::InsertRowBelow,
            KeyCode::Char('R') => SheetTableMenuAction::InsertRowAbove,
            KeyCode::Char('x') => SheetTableMenuAction::DeleteRow,
            KeyCode::Char('c') => SheetTableMenuAction::InsertColRight,
            KeyCode::Char('C') => SheetTableMenuAction::InsertColLeft,
            KeyCode::Char('X') => SheetTableMenuAction::DeleteCol,
            KeyCode::Char('m') => SheetTableMenuAction::Merge,
            KeyCode::Char('u') => SheetTableMenuAction::Unmerge,
            KeyCode::Char('a') => SheetTableMenuAction::SortAsc,
            KeyCode::Char('d') => SheetTableMenuAction::SortDesc,
            KeyCode::Char('f') => SheetTableMenuAction::FreezeRows,
            KeyCode::Char('F') => SheetTableMenuAction::FreezeCols,
            _ => return SheetTableMenuAction::None,
        };
        self.open = false;
        act
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(54, 17, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " Sheet Structure, Sort & Freeze ",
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
            return;
        }

        let items = [
            ("r", "Insert row below", theme::MOCHA_GREEN),
            ("R", "Insert row above", theme::MOCHA_GREEN),
            ("x", "Delete current row", theme::MOCHA_RED),
            ("c", "Insert column right", theme::MOCHA_SAPPHIRE),
            ("C", "Insert column left", theme::MOCHA_SAPPHIRE),
            ("X", "Delete current column", theme::MOCHA_RED),
            ("m", "Merge selected range", theme::MOCHA_MAUVE),
            ("u", "Unmerge selected range", theme::MOCHA_PEACH),
            (
                "a",
                "Sort range ascending (by cursor col)",
                theme::MOCHA_TEAL,
            ),
            (
                "d",
                "Sort range descending (by cursor col)",
                theme::MOCHA_TEAL,
            ),
            (
                "f",
                "Freeze / unfreeze rows up to cursor",
                theme::MOCHA_BLUE,
            ),
            (
                "F",
                "Freeze / unfreeze cols up to cursor",
                theme::MOCHA_BLUE,
            ),
        ];

        let mut lines: Vec<Line<'static>> = items
            .iter()
            .map(|(k, lbl, col)| {
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        format!("[{k}]"),
                        Style::default().fg(*col).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled((*lbl).to_string(), theme::text_style()),
                ])
            })
            .collect();
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  Esc / t: Close",
            theme::dim_style(),
        )));
        Paragraph::new(lines).render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Multi-Line Cell Note Modal (`N` in Editing mode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellNoteModalAction {
    None,
    Cancel,
    RequestDiscard,
    Save {
        row: usize,
        col: usize,
        note: String,
    },
}

#[derive(Debug, Clone)]
pub struct CellNoteModal {
    pub open: bool,
    pub read_only: bool,
    pub row: usize,
    pub col: usize,
    pub cell_a1: String,
    pub input: ViInput,
    initial_note: String,
}

impl Default for CellNoteModal {
    fn default() -> Self {
        Self {
            open: false,
            read_only: false,
            row: 0,
            col: 0,
            cell_a1: String::new(),
            input: ViInput::new(true, ViMode::Insert)
                .with_placeholder("Enter cell note (empty clears note)..."),
            initial_note: String::new(),
        }
    }
}

impl CellNoteModal {
    pub fn open_for(
        &mut self,
        row: usize,
        col: usize,
        cell_a1: String,
        existing: &str,
        read_only: bool,
    ) {
        self.open = true;
        self.read_only = read_only;
        self.row = row;
        self.col = col;
        self.cell_a1 = cell_a1;
        self.initial_note = existing.to_string();
        self.input.set_text(existing);
        self.input.set_mode(if read_only {
            ViMode::Normal
        } else {
            ViMode::Insert
        });
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn has_changes(&self) -> bool {
        !self.read_only && self.input.text() != self.initial_note
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CellNoteModalAction {
        if !self.open {
            return CellNoteModalAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.read_only {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.open = false;
                    return CellNoteModalAction::Cancel;
                }
                KeyCode::Char('c') if ctrl => {
                    self.open = false;
                    return CellNoteModalAction::Cancel;
                }
                KeyCode::Char('j') | KeyCode::Down | KeyCode::Char('k') | KeyCode::Up => {
                    let _ = self.input.handle_key(key);
                }
                _ => {}
            }
            return CellNoteModalAction::None;
        }
        if ctrl && key.code == KeyCode::Char('s') {
            self.open = false;
            return CellNoteModalAction::Save {
                row: self.row,
                col: self.col,
                note: self.input.text().trim_end().to_string(),
            };
        }
        if ctrl && key.code == KeyCode::Char('c') {
            if self.has_changes() {
                return CellNoteModalAction::RequestDiscard;
            }
            self.open = false;
            return CellNoteModalAction::Cancel;
        }
        if key.code == KeyCode::Esc && self.input.mode() == ViMode::Normal {
            if self.has_changes() {
                return CellNoteModalAction::RequestDiscard;
            }
            self.open = false;
            return CellNoteModalAction::Cancel;
        }
        match self.input.handle_key(key) {
            ViAction::Escape => {
                if self.has_changes() {
                    CellNoteModalAction::RequestDiscard
                } else {
                    self.open = false;
                    CellNoteModalAction::Cancel
                }
            }
            _ => CellNoteModalAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(64, 13, area);
        Clear.render(rect, buf);
        let title = if self.read_only {
            format!(" \u{f039e} Cell Note ({}) [Read-Only] ", self.cell_a1)
        } else {
            format!(" \u{f039e} Cell Note ({}) ", self.cell_a1)
        };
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
        if inner.height < 4 || inner.width < 16 {
            return None;
        }
        let input_area = Rect::new(
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            inner.height.saturating_sub(2),
        );
        let cursor = self.input.render(input_area, buf, !self.read_only);
        let hint = if self.read_only {
            "j/k: Scroll · Esc: Close"
        } else {
            "Ctrl+S: Save (empty clears) · Enter: Newline · Esc: Cancel"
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
        if self.read_only {
            None
        } else {
            cursor
        }
    }
}
