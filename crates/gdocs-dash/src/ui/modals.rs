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
    SheetRenameTab,
    SheetCellNote { row: usize, col: usize },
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
