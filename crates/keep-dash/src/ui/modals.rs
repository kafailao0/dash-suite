//! Transparent floating modals for `keep-dash`: Color Picker, Backend Search,
//! Permanent Delete confirmation, and Help keybinding sections.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::{centered_fixed_rect, HelpEntry, HelpSection};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::model::{NoteColor, NoteTab};

// ---------------------------------------------------------------------------
// Color Picker Modal (`c` / `f`)
// ---------------------------------------------------------------------------

/// Operating mode for [`ColorPickerModal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorPickerMode {
    /// Set the color of a specific note (`f` can also filter the stream by the highlighted color).
    SetNoteColor { note_id: String, current: NoteColor },
    /// Filter the card stream by a note color (`Default` / `0` clears the filter).
    FilterStream { active_filter: Option<NoteColor> },
}

/// Action emitted by [`ColorPickerModal::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorPickerAction {
    None,
    Cancel,
    SetNoteColor { note_id: String, color: NoteColor },
    SetStreamFilter(Option<NoteColor>),
}

/// Transparent floating Color Picker listing all 12 [`NoteColor`] variants with swatches.
#[derive(Debug, Clone)]
pub struct ColorPickerModal {
    pub open: bool,
    pub mode: ColorPickerMode,
    pub selected: usize,
}

impl Default for ColorPickerModal {
    fn default() -> Self {
        Self {
            open: false,
            mode: ColorPickerMode::FilterStream {
                active_filter: None,
            },
            selected: 0,
        }
    }
}

impl ColorPickerModal {
    /// Open the picker to change a note's accent color (`c`).
    pub fn open_for_note(&mut self, note_id: String, current: NoteColor) {
        self.selected = NoteColor::all()
            .iter()
            .position(|&c| c == current)
            .unwrap_or(0);
        self.mode = ColorPickerMode::SetNoteColor { note_id, current };
        self.open = true;
    }

    /// Open the picker to filter the stream by color (`f`).
    pub fn open_for_filter(&mut self, active_filter: Option<NoteColor>) {
        self.selected = active_filter
            .and_then(|target| NoteColor::all().iter().position(|&c| c == target))
            .unwrap_or(0);
        self.mode = ColorPickerMode::FilterStream { active_filter };
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn selected_color(&self) -> NoteColor {
        let all = NoteColor::all();
        all.get(self.selected)
            .copied()
            .unwrap_or(NoteColor::Default)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ColorPickerAction {
        if !self.open {
            return ColorPickerAction::None;
        }
        let len = NoteColor::all().len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                ColorPickerAction::Cancel
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.selected = (self.selected + 1) % len;
                ColorPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = (self.selected + len - 1) % len;
                ColorPickerAction::None
            }
            KeyCode::Char('g') => {
                self.selected = 0;
                ColorPickerAction::None
            }
            KeyCode::Char('G') => {
                self.selected = len.saturating_sub(1);
                ColorPickerAction::None
            }
            KeyCode::Char('0') => {
                self.open = false;
                match &self.mode {
                    ColorPickerMode::SetNoteColor { note_id, .. } => {
                        ColorPickerAction::SetNoteColor {
                            note_id: note_id.clone(),
                            color: NoteColor::Default,
                        }
                    }
                    ColorPickerMode::FilterStream { .. } => {
                        ColorPickerAction::SetStreamFilter(None)
                    }
                }
            }
            KeyCode::Char('f') => {
                let color = self.selected_color();
                self.open = false;
                let filter = if color == NoteColor::Default {
                    None
                } else {
                    Some(color)
                };
                ColorPickerAction::SetStreamFilter(filter)
            }
            KeyCode::Enter => {
                let color = self.selected_color();
                self.open = false;
                match &self.mode {
                    ColorPickerMode::SetNoteColor { note_id, .. } => {
                        ColorPickerAction::SetNoteColor {
                            note_id: note_id.clone(),
                            color,
                        }
                    }
                    ColorPickerMode::FilterStream { .. } => {
                        let filter = if color == NoteColor::Default {
                            None
                        } else {
                            Some(color)
                        };
                        ColorPickerAction::SetStreamFilter(filter)
                    }
                }
            }
            _ => ColorPickerAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 24 || area.height < 8 {
            return;
        }
        let colors = NoteColor::all();
        let height = (colors.len() as u16 + 4).min(area.height);
        let popup = centered_fixed_rect(48, height, area);
        Clear.render(popup, buf);

        let title = match &self.mode {
            ColorPickerMode::SetNoteColor { .. } => {
                " Note Color (Enter set · f filter · 0 default) "
            }
            ColorPickerMode::FilterStream { .. } => " Filter by Color (Enter filter · 0 clear) ",
        };

        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let current_marker = match &self.mode {
            ColorPickerMode::SetNoteColor { current, .. } => Some(*current),
            ColorPickerMode::FilterStream { active_filter } => *active_filter,
        };

        let mut lines: Vec<Line<'static>> = Vec::with_capacity(colors.len() + 1);
        for (idx, &color) in colors.iter().enumerate() {
            let is_selected = idx == self.selected;
            let row_style = if is_selected {
                theme::cursor_row_style()
            } else {
                theme::modal_bg_style()
            };
            let cursor_str = if is_selected { "▸ " } else { "  " };
            let swatch_style = Style::default()
                .fg(color.mocha_rgb())
                .bg(if is_selected {
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                })
                .add_modifier(Modifier::BOLD);
            let swatch = if color == NoteColor::Default {
                "○ "
            } else {
                "● "
            };

            let label = match (&self.mode, color) {
                (ColorPickerMode::FilterStream { .. }, NoteColor::Default) => {
                    "All colors (clear filter)".to_string()
                }
                _ => color.label().to_string(),
            };

            let suffix = if current_marker == Some(color) {
                "  ✓"
            } else {
                ""
            };

            lines.push(
                Line::from(vec![
                    Span::styled(cursor_str, row_style),
                    Span::styled(swatch, swatch_style),
                    Span::styled(label, row_style),
                    Span::styled(
                        suffix,
                        Style::default().fg(theme::MOCHA_GREEN).bg(if is_selected {
                            theme::MOCHA_SURFACE0
                        } else {
                            Color::Reset
                        }),
                    ),
                ])
                .style(row_style),
            );
        }

        Paragraph::new(lines)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Backend Search Modal (`S`)
// ---------------------------------------------------------------------------

/// Action emitted by [`BackendSearchModal::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendSearchAction {
    None,
    Cancel,
    Submit(String),
}

/// Transparent floating backend search modal calling `backend.search(&query)`.
#[derive(Debug, Clone)]
pub struct BackendSearchModal {
    pub open: bool,
    pub input: ViInput,
}

impl Default for BackendSearchModal {
    fn default() -> Self {
        Self {
            open: false,
            input: ViInput::single_line().with_placeholder("Search notes across backend..."),
        }
    }
}

impl BackendSearchModal {
    pub fn open_with(&mut self, initial: &str) {
        self.input.set_text(initial);
        self.input.set_mode(ViMode::Insert);
        let _ = self
            .input
            .handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> BackendSearchAction {
        if !self.open {
            return BackendSearchAction::None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            let q = self.input.text().trim().to_string();
            self.open = false;
            return if q.is_empty() {
                BackendSearchAction::Cancel
            } else {
                BackendSearchAction::Submit(q)
            };
        }
        match self.input.handle_key(key) {
            ViAction::Submit => {
                let q = self.input.text().trim().to_string();
                self.open = false;
                if q.is_empty() {
                    BackendSearchAction::Cancel
                } else {
                    BackendSearchAction::Submit(q)
                }
            }
            ViAction::Escape => {
                self.open = false;
                BackendSearchAction::Cancel
            }
            ViAction::Handled | ViAction::Ignored => BackendSearchAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 24 || area.height < 5 {
            return None;
        }
        let popup = centered_fixed_rect(64, 5, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Backend Search (Enter search · Esc cancel) ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        if inner.height == 0 || inner.width < 2 {
            return None;
        }
        let y = inner.y + inner.height / 2;
        let field_area = Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1);
        self.input.render(field_area, buf, true)
    }
}

// ---------------------------------------------------------------------------
// Permanent Delete Confirmation Modal (`D` in Trash tab)
// ---------------------------------------------------------------------------

/// Action emitted by [`PermanentDeleteModal::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermanentDeleteAction {
    None,
    Cancel,
    Confirm(String),
}

/// Transparent confirmation modal for permanently deleting a note from Trash.
#[derive(Debug, Clone, Default)]
pub struct PermanentDeleteModal {
    pub open: bool,
    pub note_id: String,
    pub note_title: String,
    /// 0 = Cancel, 1 = Delete Permanently
    pub selected: usize,
}

impl PermanentDeleteModal {
    pub fn open_for(&mut self, note_id: String, note_title: String) {
        self.note_id = note_id;
        self.note_title = note_title;
        self.selected = 0;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PermanentDeleteAction {
        if !self.open {
            return PermanentDeleteAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('c') => {
                self.open = false;
                PermanentDeleteAction::Cancel
            }
            KeyCode::Char('d') | KeyCode::Char('y') => {
                self.open = false;
                PermanentDeleteAction::Confirm(self.note_id.clone())
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('h')
            | KeyCode::Char('l')
            | KeyCode::Tab
            | KeyCode::BackTab => {
                self.selected = 1 - self.selected;
                PermanentDeleteAction::None
            }
            KeyCode::Enter => {
                self.open = false;
                if self.selected == 1 {
                    PermanentDeleteAction::Confirm(self.note_id.clone())
                } else {
                    PermanentDeleteAction::Cancel
                }
            }
            _ => PermanentDeleteAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 26 || area.height < 6 {
            return;
        }
        let popup = centered_fixed_rect(54, 7, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Delete Permanently ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::error_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let title_display = if self.note_title.trim().is_empty() {
            "(untitled note)".to_string()
        } else {
            format!("\"{}\"", crate::ui::truncate_width(&self.note_title, 34))
        };

        let btn = |label: &str, idx: usize, danger: bool| -> Span<'static> {
            let style = if self.selected == idx {
                let bg = if danger {
                    theme::MOCHA_RED
                } else {
                    theme::MOCHA_LAVENDER
                };
                Style::default()
                    .bg(bg)
                    .fg(theme::MOCHA_CRUST)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::subtext_style()
            };
            Span::styled(format!(" {label} "), style)
        };

        let lines = vec![
            Line::from(Span::styled(
                format!("Permanently delete {title_display}?"),
                theme::text_style(),
            )),
            Line::from(Span::styled("This cannot be undone.", theme::muted_style())),
            Line::default(),
            Line::from(vec![
                btn("[Esc] Cancel", 0, false),
                Span::raw("  "),
                btn("[d] Delete Forever", 1, true),
            ]),
        ];

        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Filter Menu Modal (`f`)
// ---------------------------------------------------------------------------

/// Action emitted by [`FilterMenuModal::handle_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMenuAction {
    None,
    Close,
    SelectTab(NoteTab),
    OpenColorFilter,
    ClearFilter,
}

const FILTER_MENU_ITEMS: [(&str, &str); 7] = [
    ("a", "All notes"),
    ("p", "Pinned notes"),
    ("l", "Checklists"),
    ("r", "Archive"),
    ("t", "Trash"),
    ("c", "Filter by color..."),
    ("x", "Clear active filters"),
];

/// Transparent floating Filter Menu modal (`f`) for quick tab switching, color filtering, and clearing.
#[derive(Debug, Clone, Default)]
pub struct FilterMenuModal {
    pub open: bool,
    pub selected: usize,
    pub active_tab: NoteTab,
    pub active_color: Option<NoteColor>,
}

impl FilterMenuModal {
    pub fn open_with(&mut self, active_tab: NoteTab, active_color: Option<NoteColor>) {
        self.active_tab = active_tab;
        self.active_color = active_color;
        self.selected = active_tab.index().min(FILTER_MENU_ITEMS.len() - 1);
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> FilterMenuAction {
        if !self.open {
            return FilterMenuAction::None;
        }
        let len = FILTER_MENU_ITEMS.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('f') | KeyCode::Char('q') => {
                self.open = false;
                FilterMenuAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.selected = (self.selected + 1) % len;
                FilterMenuAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = (self.selected + len - 1) % len;
                FilterMenuAction::None
            }
            KeyCode::Char('g') => {
                self.selected = 0;
                FilterMenuAction::None
            }
            KeyCode::Char('G') => {
                self.selected = len - 1;
                FilterMenuAction::None
            }
            KeyCode::Char('a') => {
                self.open = false;
                FilterMenuAction::SelectTab(NoteTab::All)
            }
            KeyCode::Char('p') => {
                self.open = false;
                FilterMenuAction::SelectTab(NoteTab::Pinned)
            }
            KeyCode::Char('l') => {
                self.open = false;
                FilterMenuAction::SelectTab(NoteTab::Lists)
            }
            KeyCode::Char('r') => {
                self.open = false;
                FilterMenuAction::SelectTab(NoteTab::Archive)
            }
            KeyCode::Char('t') => {
                self.open = false;
                FilterMenuAction::SelectTab(NoteTab::Trash)
            }
            KeyCode::Char('c') => {
                self.open = false;
                FilterMenuAction::OpenColorFilter
            }
            KeyCode::Char('x') => {
                self.open = false;
                FilterMenuAction::ClearFilter
            }
            KeyCode::Enter => {
                self.open = false;
                match self.selected {
                    0 => FilterMenuAction::SelectTab(NoteTab::All),
                    1 => FilterMenuAction::SelectTab(NoteTab::Pinned),
                    2 => FilterMenuAction::SelectTab(NoteTab::Lists),
                    3 => FilterMenuAction::SelectTab(NoteTab::Archive),
                    4 => FilterMenuAction::SelectTab(NoteTab::Trash),
                    5 => FilterMenuAction::OpenColorFilter,
                    _ => FilterMenuAction::ClearFilter,
                }
            }
            _ => FilterMenuAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 26 || area.height < 9 {
            return;
        }
        let height = (FILTER_MENU_ITEMS.len() as u16 + 3).min(area.height);
        let popup = centered_fixed_rect(44, height, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Filter Menu (j/k · Enter · Esc) ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let lines: Vec<Line<'static>> = FILTER_MENU_ITEMS
            .iter()
            .enumerate()
            .map(|(idx, (hotkey, label))| {
                let is_sel = idx == self.selected;
                let row_bg = if is_sel {
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                };
                let row_style = if is_sel {
                    theme::cursor_row_style()
                } else {
                    theme::modal_bg_style()
                };
                let is_active_tab = idx < 5 && self.active_tab.index() == idx;
                let mut spans = vec![
                    Span::styled("  ", Style::default().bg(row_bg)),
                    Span::styled(format!("[{hotkey}] "), theme::key_hint_style().bg(row_bg)),
                    Span::styled((*label).to_string(), row_style),
                ];
                if is_active_tab {
                    spans.push(Span::styled(
                        "  ✓",
                        Style::default().fg(theme::MOCHA_GREEN).bg(row_bg),
                    ));
                } else if idx == 5 {
                    if let Some(color) = self.active_color {
                        spans.push(Span::styled(
                            format!("  ● {}", color.label()),
                            Style::default().fg(color.mocha_rgb()).bg(row_bg),
                        ));
                    }
                }
                Line::from(spans).style(row_style)
            })
            .collect();

        Paragraph::new(lines)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Help Modal Sections (`?`)
// ---------------------------------------------------------------------------

/// Build the searchable help sections displayed by `dash_ui::modals::HelpModal`.
pub fn build_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Navigation & Tabs",
            vec![
                HelpEntry::new("1-5", "Switch tabs (All, Pinned, Lists, Archive, Trash)"),
                HelpEntry::new("h / l / ← / →", "Switch previous / next tab"),
                HelpEntry::new("Tab / S-Tab", "Next / previous tab"),
                HelpEntry::new("j / k", "Move across notes and checklist items"),
                HelpEntry::new("J / K", "Jump directly to next / previous note"),
                HelpEntry::new("g / G", "Jump to top / bottom of stream"),
                HelpEntry::new("Ctrl-d / Ctrl-u", "Page down / page up"),
                HelpEntry::new("z / Z", "Fold/unfold focused note or all visible notes"),
            ],
        ),
        HelpSection::new(
            "Checklists",
            vec![
                HelpEntry::new(
                    "Space / x",
                    "Toggle focused checklist item checked/unchecked",
                ),
                HelpEntry::new("H", "Toggle hiding completed checklist items"),
                HelpEntry::new("o / I", "Insert new item below / above current item"),
                HelpEntry::new("d", "Remove focused checklist item (undoable with u)"),
                HelpEntry::new("Ctrl-j / Ctrl-k", "Move checklist item down / up"),
                HelpEntry::new("Alt-j / Alt-k", "Move checklist item down / up"),
                HelpEntry::new("] / [", "Move checklist item down / up"),
            ],
        ),
        HelpSection::new(
            "In-Place & External Editing",
            vec![
                HelpEntry::new("n / N", "Create new text note / checklist at top of stream"),
                HelpEntry::new(
                    "Enter / e",
                    "Edit focused checklist item or note body in place",
                ),
                HelpEntry::new("t", "Edit focused note title in place"),
                HelpEntry::new("Ctrl-s", "Save active in-place edit immediately"),
                HelpEntry::new("Esc", "Vi Insert -> Normal -> Cancel (prompts if modified)"),
                HelpEntry::new(
                    "v / Ctrl-v",
                    "Edit focused note in external $EDITOR (diffs checklists)",
                ),
            ],
        ),
        HelpSection::new(
            "Organize",
            vec![
                HelpEntry::new("p", "Toggle pin on focused note"),
                HelpEntry::new("c", "Open Color Picker modal (Enter sets, f filters)"),
                HelpEntry::new("f", "Open Filter Menu (tabs, color filter, clear)"),
                HelpEntry::new("a", "Toggle archive on focused note"),
                HelpEntry::new("D", "Move note to Trash (or permanently delete in Trash)"),
                HelpEntry::new("u", "Undo last delete / item removal, or restore in Trash"),
            ],
        ),
        HelpSection::new(
            "Search, Clipboard & Tools",
            vec![
                HelpEntry::new("/", "Inline local filter bar"),
                HelpEntry::new("S", "Backend search modal"),
                HelpEntry::new("R", "Sync notes from backend"),
                HelpEntry::new("L", "Sign in to Google Keep"),
                HelpEntry::new("O", "Open Link Picker for URLs in focused note"),
                HelpEntry::new("y / Y", "Copy item/body or full Markdown via OSC 52"),
                HelpEntry::new("?", "Toggle this Help modal"),
                HelpEntry::new(
                    "Esc",
                    "Clear active filter/search, or open Exit/Restart modal",
                ),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn color_picker_modal_renders_with_transparent_background_and_all_colors() {
        let mut modal = ColorPickerModal::default();
        modal.open_for_note("note-1".to_string(), NoteColor::Teal);
        assert_eq!(modal.selected_color(), NoteColor::Teal);

        let area = Rect::new(0, 0, 80, 30);
        let mut buf = Buffer::empty(area);
        // Pre-fill background with a marker color outside the modal to verify Clear + Color::Reset
        for y in 0..area.height {
            for x in 0..area.width {
                buf[(x, y)].set_bg(Color::Rgb(10, 10, 10));
            }
        }

        modal.render(area, &mut buf);

        let height = (NoteColor::all().len() as u16 + 4).min(area.height);
        let popup = centered_fixed_rect(48, height, area);

        // Border cells must use Color::Reset (transparent)
        assert_eq!(buf[(popup.x, popup.y)].bg, Color::Reset);
        assert_eq!(
            buf[(popup.x + popup.width - 1, popup.y + popup.height - 1)].bg,
            Color::Reset
        );

        // Unselected row inside the modal must have Color::Reset background
        let first_row_y = popup.y + 1;
        assert_eq!(buf[(popup.x + 1, first_row_y)].bg, Color::Reset);

        // Modal text contains all color labels
        let rendered: String = (popup.y..popup.y + popup.height)
            .map(|y| {
                (popup.x..popup.x + popup.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Coral"));
        assert!(rendered.contains("Teal"));
        assert!(rendered.contains("Rosewater"));
    }

    #[test]
    fn color_picker_modal_key_actions() {
        let mut modal = ColorPickerModal::default();
        modal.open_for_note("n1".into(), NoteColor::Default);

        // Move down to Coral and press Enter -> SetNoteColor
        let act = modal.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(act, ColorPickerAction::None);
        assert_eq!(modal.selected_color(), NoteColor::Coral);

        let act = modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            act,
            ColorPickerAction::SetNoteColor {
                note_id: "n1".into(),
                color: NoteColor::Coral,
            }
        );
        assert!(!modal.open);

        // Re-open in SetNoteColor mode and press `f` -> filters stream by selected color
        modal.open_for_note("n1".into(), NoteColor::Yellow);
        let act = modal.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert_eq!(
            act,
            ColorPickerAction::SetStreamFilter(Some(NoteColor::Yellow))
        );

        // Open in FilterStream mode and press `0` -> clears filter
        modal.open_for_filter(Some(NoteColor::Blue));
        let act = modal.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE));
        assert_eq!(act, ColorPickerAction::SetStreamFilter(None));
    }

    #[test]
    fn permanent_delete_and_search_modals_use_transparent_background() {
        let area = Rect::new(0, 0, 80, 24);

        // PermanentDeleteModal
        let mut del = PermanentDeleteModal::default();
        del.open_for("n9".into(), "Secret Plan".into());
        let mut buf = Buffer::empty(area);
        del.render(area, &mut buf);
        let del_popup = centered_fixed_rect(54, 7, area);
        assert_eq!(buf[(del_popup.x, del_popup.y)].bg, Color::Reset);
        assert_eq!(buf[(del_popup.x + 1, del_popup.y + 1)].bg, Color::Reset);

        // BackendSearchModal
        let mut search = BackendSearchModal::default();
        search.open_with("groceries");
        let mut buf2 = Buffer::empty(area);
        let cursor = search.render(area, &mut buf2);
        assert!(cursor.is_some());
        let s_popup = centered_fixed_rect(64, 5, area);
        assert_eq!(buf2[(s_popup.x, s_popup.y)].bg, Color::Reset);
        assert_eq!(buf2[(s_popup.x + 1, s_popup.y + 1)].bg, Color::Reset);
    }

    #[test]
    fn filter_menu_modal_renders_transparent_and_handles_shortcuts() {
        let mut menu = FilterMenuModal::default();
        menu.open_with(NoteTab::Pinned, Some(NoteColor::Yellow));
        assert!(menu.open);
        assert_eq!(menu.selected, 1);

        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        for y in 0..area.height {
            for x in 0..area.width {
                buf[(x, y)].set_bg(Color::Rgb(15, 15, 15));
            }
        }
        menu.render(area, &mut buf);

        let height = (FILTER_MENU_ITEMS.len() as u16 + 3).min(area.height);
        let popup = centered_fixed_rect(44, height, area);
        assert_eq!(buf[(popup.x, popup.y)].bg, Color::Reset);
        assert_eq!(buf[(popup.x + 1, popup.y + 1)].bg, Color::Reset);
        assert_eq!(buf[(popup.x + 1, popup.y + 2)].bg, theme::MOCHA_SURFACE0);

        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
            FilterMenuAction::SelectTab(NoteTab::Lists)
        );
        assert!(!menu.open);

        menu.open_with(NoteTab::All, None);
        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
            FilterMenuAction::OpenColorFilter
        );

        menu.open_with(NoteTab::All, Some(NoteColor::Blue));
        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            FilterMenuAction::ClearFilter
        );

        menu.open_with(NoteTab::All, None);
        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)),
            FilterMenuAction::Close
        );

        menu.open_with(NoteTab::All, None);
        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            FilterMenuAction::None
        );
        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            FilterMenuAction::None
        );
        assert_eq!(
            menu.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            FilterMenuAction::SelectTab(NoteTab::Lists)
        );
    }
}
