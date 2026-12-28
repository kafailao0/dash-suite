//! Transparent floating modals for `drive-dash` (prompts, local file picker, export picker,
//! sort menu, inspector/spotter, sharing/permissions, full-screen viewer, task queue, confirm).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_auth::expand_tilde;
use dash_ui::modals::{centered_fixed_rect, centered_rect};
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::model::{
    format_size, CreateKind, DriveItem, DrivePermission, ExportOption, SortKey, SortOrder,
    TaskEntry, TaskStatus,
};
use crate::ui::truncate_to_width;

fn fill_transparent_popup(popup: Rect, buf: &mut Buffer) {
    Clear.render(popup, buf);
    for y in popup.y..popup.y + popup.height {
        for x in popup.x..popup.x + popup.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(theme::modal_bg_style());
        }
    }
}

fn modal_block(title: impl Into<String>, border_color: Color) -> Block<'static> {
    Block::default()
        .title(Span::styled(
            title.into(),
            Style::default()
                .fg(theme::MOCHA_MAUVE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color).bg(Color::Reset))
        .style(theme::modal_bg_style())
}

// ---------------------------------------------------------------------------
// Unified Text Prompt Modal (Rename, Create, Search, Filter, Upload/Download Path)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptKind {
    Rename {
        file_id: String,
    },
    Create {
        kind: CreateKind,
    },
    GlobalSearch,
    LocalFilter,
    DownloadDir {
        item_ids: Vec<String>,
        export_override: Option<(String, String)>, // (ext, mime)
    },
    UploadPath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptAction {
    None,
    Cancel,
    Submit { kind: PromptKind, value: String },
    OpenLocalPicker,
}

#[derive(Debug, Clone)]
pub struct PromptModal {
    pub open: bool,
    pub kind: PromptKind,
    pub title: String,
    pub subtitle: String,
    pub input: ViInput,
    pub error: Option<String>,
}

impl Default for PromptModal {
    fn default() -> Self {
        Self {
            open: false,
            kind: PromptKind::GlobalSearch,
            title: String::new(),
            subtitle: String::new(),
            input: ViInput::new(false, ViMode::Insert),
            error: None,
        }
    }
}

impl PromptModal {
    pub fn open_prompt(
        &mut self,
        kind: PromptKind,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        initial_value: &str,
        placeholder: impl Into<String>,
    ) {
        self.kind = kind;
        self.title = title.into();
        self.subtitle = subtitle.into();
        self.input = ViInput::new(false, ViMode::Insert).with_placeholder(placeholder.into());
        if !initial_value.is_empty() {
            self.input.set_text(initial_value);
            self.input.set_mode(ViMode::Insert);
            for _ in 0..initial_value.chars().count() {
                let _ = self
                    .input
                    .handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
            }
        }
        self.error = None;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.error = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PromptAction {
        if !self.open {
            return PromptAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // Smart Create: Tab / Shift-Tab cycles CreateKind
        if let PromptKind::Create { ref mut kind } = self.kind {
            if key.code == KeyCode::Tab {
                *kind = kind.next();
                return PromptAction::None;
            }
            if key.code == KeyCode::BackTab {
                *kind = kind.prev();
                return PromptAction::None;
            }
        }

        // Upload / Download path prompt: Tab path completion & Ctrl-f local file picker
        if matches!(
            self.kind,
            PromptKind::UploadPath | PromptKind::DownloadDir { .. }
        ) {
            if ctrl && key.code == KeyCode::Char('f') && matches!(self.kind, PromptKind::UploadPath)
            {
                self.open = false;
                return PromptAction::OpenLocalPicker;
            }
            if key.code == KeyCode::Tab {
                let current = self.input.text();
                if let Some(completed) = complete_local_path(&current) {
                    self.input.set_text(&completed);
                    self.input.set_mode(ViMode::Insert);
                    for _ in 0..completed.chars().count() {
                        let _ = self
                            .input
                            .handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
                    }
                    self.error = None;
                }
                return PromptAction::None;
            }
        }

        if key.code == KeyCode::Esc && self.input.mode() == ViMode::Normal {
            self.close();
            return PromptAction::Cancel;
        }

        match self.input.handle_key(key) {
            ViAction::Submit => {
                let val = self.input.text().trim().to_string();
                let kind = self.kind.clone();
                if val.is_empty() && !matches!(kind, PromptKind::LocalFilter) {
                    self.error = Some("Input cannot be empty".to_string());
                    return PromptAction::None;
                }
                self.close();
                PromptAction::Submit { kind, value: val }
            }
            ViAction::Escape => {
                self.close();
                PromptAction::Cancel
            }
            _ => PromptAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 28 || area.height < 8 {
            return None;
        }
        let w = area.width.saturating_sub(4).clamp(36, 74);
        let h = if matches!(self.kind, PromptKind::Create { .. }) {
            10
        } else {
            8
        };
        let popup = centered_fixed_rect(w, h.min(area.height.saturating_sub(2)), area);
        fill_transparent_popup(popup, buf);

        let block = modal_block(format!(" {} ", self.title), theme::MOCHA_LAVENDER);
        let inner = block.inner(popup);
        block.render(popup, buf);

        let pad_x = inner.x + 1;
        let text_w = inner.width.saturating_sub(2);
        let mut y = inner.y;

        if !self.subtitle.is_empty() && y < inner.y + inner.height {
            buf.set_line(
                pad_x,
                y,
                &Line::from(Span::styled(
                    truncate_to_width(&self.subtitle, usize::from(text_w)),
                    theme::subtext_style().bg(Color::Reset),
                )),
                text_w,
            );
            y += 1;
        }

        if let PromptKind::Create { kind } = self.kind {
            if y < inner.y + inner.height {
                let mut spans = vec![Span::styled(
                    "Type: ",
                    theme::muted_style().bg(Color::Reset),
                )];
                spans.push(Span::styled(
                    format!(" {} ", kind.label()),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_LAVENDER)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    "  (Tab to switch)",
                    theme::dim_style().bg(Color::Reset),
                ));
                buf.set_line(pad_x, y, &Line::from(spans), text_w);
                y += 1;
            }
        }

        // Input line
        let mut cursor_pos = None;
        y += 1;
        if y < inner.y + inner.height {
            let text = self.input.text();
            let inner_w = usize::from(text_w).saturating_sub(4);
            let col = self.input.cursor().1;
            let (shown, cursor_off) = if text.is_empty() {
                (String::new(), 0)
            } else {
                let chars: Vec<char> = text.chars().collect();
                let scroll = col.saturating_sub(inner_w.saturating_sub(1));
                let slice: String = chars.into_iter().skip(scroll).take(inner_w).collect();
                (slice, col.saturating_sub(scroll))
            };
            let content_span = if text.is_empty() {
                Span::styled(
                    truncate_to_width("type here…", inner_w),
                    theme::dim_style().bg(Color::Reset),
                )
            } else {
                Span::styled(shown, theme::text_style().bg(Color::Reset))
            };
            let border_s = Style::default().fg(theme::MOCHA_LAVENDER).bg(Color::Reset);
            buf.set_line(
                pad_x,
                y,
                &Line::from(vec![Span::styled("│ ", border_s), content_span]),
                text_w,
            );
            cursor_pos = Some((pad_x + 2 + (cursor_off as u16).min(inner_w as u16), y));
            y += 1;
        }

        if let Some(ref err) = self.error {
            if y < inner.y + inner.height {
                buf.set_line(
                    pad_x,
                    y,
                    &Line::from(Span::styled(
                        truncate_to_width(err, usize::from(text_w)),
                        theme::error_style().bg(Color::Reset),
                    )),
                    text_w,
                );
            }
        }

        // Bottom hints
        let hy = inner.y + inner.height.saturating_sub(1);
        let hints_text = match self.kind {
            PromptKind::UploadPath => {
                "Enter Upload  Tab Complete  Ctrl-f Local Browser  Esc Cancel"
            }
            PromptKind::DownloadDir { .. } => "Enter Download  Tab Complete  Esc Cancel",
            PromptKind::Create { .. } => "Enter Create  Tab Change Type  Esc Cancel",
            PromptKind::GlobalSearch => {
                "Enter Search (try type:pdf, starred, owner:me)  Esc Cancel"
            }
            _ => "Enter Confirm  Esc Cancel",
        };
        buf.set_line(
            pad_x,
            hy,
            &Line::from(Span::styled(
                truncate_to_width(hints_text, usize::from(text_w)),
                theme::dim_style().bg(Color::Reset),
            )),
            text_w,
        );

        cursor_pos
    }
}

/// Complete a local filesystem path prefix (`~` expanded), returning the longest common prefix.
pub fn complete_local_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let expanded = if trimmed.is_empty() {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    } else {
        expand_tilde(Path::new(trimmed))
    };

    let (dir, prefix) = if expanded.is_dir() && trimmed.ends_with('/') {
        (expanded.as_path(), "")
    } else {
        let parent = expanded.parent().unwrap_or_else(|| Path::new("."));
        let name = expanded.file_name().and_then(|n| n.to_str()).unwrap_or("");
        (parent, name)
    };

    let entries = fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix))
        })
        .collect();
    matches.sort();
    if matches.is_empty() {
        return None;
    }

    let chosen = if matches.len() == 1 {
        let mut s = matches[0].to_string_lossy().to_string();
        if matches[0].is_dir() && !s.ends_with('/') {
            s.push('/');
        }
        s
    } else {
        let first = matches[0].to_string_lossy().to_string();
        let mut common = first;
        for m in &matches[1..] {
            let ms = m.to_string_lossy();
            let shared_len = common
                .chars()
                .zip(ms.chars())
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a.len_utf8())
                .sum();
            common.truncate(shared_len);
        }
        common
    };

    // Preserve leading `~/` if the user typed `~/`
    if trimmed.starts_with("~/") {
        if let Some(home) = dirs::home_dir() {
            if let Some(rest) = chosen.strip_prefix(&home.to_string_lossy().to_string()) {
                return Some(format!("~{rest}"));
            }
        }
    }
    Some(chosen)
}

// ---------------------------------------------------------------------------
// Interactive Local File Picker Modal (for Upload `U` -> `Ctrl-f`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LocalFsEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalPickerAction {
    None,
    Close,
    Upload(Vec<PathBuf>),
}

#[derive(Debug, Clone, Default)]
pub struct LocalPickerModal {
    pub open: bool,
    pub current_dir: PathBuf,
    pub entries: Vec<LocalFsEntry>,
    pub cursor: usize,
    pub scroll: usize,
    pub selected: HashSet<PathBuf>,
    pub show_hidden: bool,
    pub error: Option<String>,
}

impl LocalPickerModal {
    pub fn open_at(&mut self, start_dir: PathBuf) {
        self.current_dir = if start_dir.is_dir() {
            start_dir
        } else {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
        };
        self.selected.clear();
        self.cursor = 0;
        self.scroll = 0;
        self.error = None;
        self.open = true;
        self.reload();
    }

    pub fn reload(&mut self) {
        self.entries.clear();
        self.error = None;
        match fs::read_dir(&self.current_dir) {
            Ok(rd) => {
                for entry in rd.flatten() {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !self.show_hidden && name.starts_with('.') {
                        continue;
                    }
                    let meta = entry.metadata().ok();
                    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    self.entries.push(LocalFsEntry {
                        path,
                        name,
                        is_dir,
                        size,
                    });
                }
                self.entries.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                });
                if self.cursor >= self.entries.len() {
                    self.cursor = self.entries.len().saturating_sub(1);
                }
            }
            Err(err) => {
                self.error = Some(format!("Cannot read directory: {err}"));
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LocalPickerAction {
        if !self.open {
            return LocalPickerAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                LocalPickerAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.cursor + 1 < self.entries.len() {
                    self.cursor += 1;
                }
                LocalPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                LocalPickerAction::None
            }
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => {
                if let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) {
                    let prev_name = self.current_dir.clone();
                    self.current_dir = parent;
                    self.cursor = 0;
                    self.scroll = 0;
                    self.reload();
                    if let Some(idx) = self.entries.iter().position(|e| e.path == prev_name) {
                        self.cursor = idx;
                    }
                }
                LocalPickerAction::None
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(entry) = self.entries.get(self.cursor) {
                    if entry.is_dir {
                        self.current_dir = entry.path.clone();
                        self.cursor = 0;
                        self.scroll = 0;
                        self.reload();
                    }
                }
                LocalPickerAction::None
            }
            KeyCode::Char(' ') => {
                if let Some(entry) = self.entries.get(self.cursor) {
                    let p = entry.path.clone();
                    if !self.selected.remove(&p) {
                        self.selected.insert(p);
                    }
                    if self.cursor + 1 < self.entries.len() {
                        self.cursor += 1;
                    }
                }
                LocalPickerAction::None
            }
            KeyCode::Char('.') => {
                self.show_hidden = !self.show_hidden;
                self.reload();
                LocalPickerAction::None
            }
            KeyCode::Char('~') => {
                if let Some(home) = dirs::home_dir() {
                    self.current_dir = home;
                    self.cursor = 0;
                    self.scroll = 0;
                    self.reload();
                }
                LocalPickerAction::None
            }
            KeyCode::Enter => {
                let paths = if !self.selected.is_empty() {
                    let mut v: Vec<PathBuf> = self.selected.iter().cloned().collect();
                    v.sort();
                    v
                } else if let Some(entry) = self.entries.get(self.cursor) {
                    vec![entry.path.clone()]
                } else {
                    return LocalPickerAction::None;
                };
                self.open = false;
                LocalPickerAction::Upload(paths)
            }
            _ => LocalPickerAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 32 || area.height < 10 {
            return;
        }
        let popup = centered_rect(72, 74, area);
        fill_transparent_popup(popup, buf);

        let title = format!(" Upload — Local Browser ({}) ", self.current_dir.display());
        let block = modal_block(title, theme::MOCHA_TEAL);
        let inner = block.inner(popup);
        block.render(popup, buf);

        let list_h = usize::from(inner.height.saturating_sub(2));
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if list_h > 0 && self.cursor >= self.scroll + list_h {
            self.scroll = self.cursor + 1 - list_h;
        }

        if let Some(ref err) = self.error {
            buf.set_line(
                inner.x + 1,
                inner.y,
                &Line::from(Span::styled(
                    err.as_str(),
                    theme::error_style().bg(Color::Reset),
                )),
                inner.width.saturating_sub(2),
            );
        } else if self.entries.is_empty() {
            buf.set_line(
                inner.x + 1,
                inner.y,
                &Line::from(Span::styled(
                    "(empty directory)",
                    theme::muted_style().bg(Color::Reset),
                )),
                inner.width.saturating_sub(2),
            );
        } else {
            let max_w = usize::from(inner.width.saturating_sub(2));
            for (offset, entry) in self
                .entries
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(list_h)
            {
                let y = inner.y + (offset - self.scroll) as u16;
                let is_cur = offset == self.cursor;
                let is_sel = self.selected.contains(&entry.path);
                let bg = if is_cur {
                    theme::MOCHA_SURFACE0
                } else if is_sel {
                    theme::TINT_SELECTION_BG
                } else {
                    Color::Reset
                };
                for x in inner.x..inner.x + inner.width {
                    buf[(x, y)]
                        .set_symbol(" ")
                        .set_style(Style::default().bg(bg));
                }
                let mark = if is_sel {
                    "▌ "
                } else if is_cur {
                    "▸ "
                } else {
                    "  "
                };
                let icon = if entry.is_dir { " " } else { "󰈔 " };
                let sz = if entry.is_dir {
                    "dir".to_string()
                } else {
                    format_size(entry.size)
                };
                let name_budget =
                    max_w.saturating_sub(mark.width() + icon.width() + sz.width() + 2);
                let name = truncate_to_width(&entry.name, name_budget);
                let fg = if entry.is_dir {
                    theme::MOCHA_BLUE
                } else {
                    theme::MOCHA_TEXT
                };
                buf.set_line(
                    inner.x + 1,
                    y,
                    &Line::from(vec![
                        Span::styled(mark, Style::default().fg(theme::MOCHA_GREEN).bg(bg)),
                        Span::styled(icon, Style::default().fg(fg).bg(bg)),
                        Span::styled(name, Style::default().fg(fg).bg(bg)),
                    ]),
                    inner.width.saturating_sub(2),
                );
                let sx = inner.x + inner.width.saturating_sub(sz.width() as u16 + 1);
                buf.set_line(
                    sx,
                    y,
                    &Line::from(Span::styled(
                        sz,
                        Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg),
                    )),
                    inner.width,
                );
            }
        }

        let hy = inner.y + inner.height.saturating_sub(1);
        let hint = format!(
            "h/l Nav  Space Select ({})  . Hidden  ~ Home  Enter Upload  Esc Cancel",
            self.selected.len()
        );
        buf.set_line(
            inner.x + 1,
            hy,
            &Line::from(Span::styled(
                truncate_to_width(&hint, usize::from(inner.width.saturating_sub(2))),
                theme::dim_style().bg(Color::Reset),
            )),
            inner.width.saturating_sub(2),
        );
    }
}

// ---------------------------------------------------------------------------
// Export Format Picker Modal (Google Workspace downloads)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportPickerAction {
    None,
    Close,
    Selected {
        item_ids: Vec<String>,
        ext: String,
        mime_type: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ExportPickerModal {
    pub open: bool,
    pub item_name: String,
    pub item_ids: Vec<String>,
    pub options: Vec<ExportOption>,
    pub selected: usize,
}

impl ExportPickerModal {
    pub fn open_for(
        &mut self,
        item_name: String,
        item_ids: Vec<String>,
        options: Vec<ExportOption>,
        default_ext: &str,
    ) {
        self.item_name = item_name;
        self.item_ids = item_ids;
        self.selected = options
            .iter()
            .position(|o| o.ext.eq_ignore_ascii_case(default_ext))
            .unwrap_or(0);
        self.options = options;
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ExportPickerAction {
        if !self.open {
            return ExportPickerAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                ExportPickerAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.selected + 1 < self.options.len() {
                    self.selected += 1;
                }
                ExportPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                ExportPickerAction::None
            }
            KeyCode::Char(c @ '1'..='9') => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(opt) = self.options.get(idx).cloned() {
                    self.open = false;
                    return ExportPickerAction::Selected {
                        item_ids: self.item_ids.clone(),
                        ext: opt.ext.to_string(),
                        mime_type: opt.mime_type.to_string(),
                    };
                }
                ExportPickerAction::None
            }
            KeyCode::Enter => {
                if let Some(opt) = self.options.get(self.selected).cloned() {
                    self.open = false;
                    return ExportPickerAction::Selected {
                        item_ids: self.item_ids.clone(),
                        ext: opt.ext.to_string(),
                        mime_type: opt.mime_type.to_string(),
                    };
                }
                ExportPickerAction::None
            }
            _ => ExportPickerAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 28 || area.height < 8 {
            return;
        }
        let h = (self.options.len() as u16 + 5).min(area.height.saturating_sub(2));
        let popup = centered_fixed_rect(54.min(area.width.saturating_sub(4)), h, area);
        fill_transparent_popup(popup, buf);

        let block = modal_block(
            format!(" Export {} ", truncate_to_width(&self.item_name, 34)),
            theme::MOCHA_SAPPHIRE,
        );
        let inner = block.inner(popup);
        block.render(popup, buf);

        for (idx, opt) in self.options.iter().enumerate() {
            let y = inner.y + idx as u16;
            if y + 1 >= inner.y + inner.height {
                break;
            }
            let is_sel = idx == self.selected;
            let bg = if is_sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            for x in inner.x..inner.x + inner.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(Style::default().bg(bg));
            }
            buf.set_line(
                inner.x + 1,
                y,
                &Line::from(vec![
                    Span::styled(
                        format!("[{}] ", idx + 1),
                        Style::default()
                            .fg(theme::MOCHA_PEACH)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(opt.label, Style::default().fg(theme::MOCHA_TEXT).bg(bg)),
                ]),
                inner.width.saturating_sub(2),
            );
        }

        let hy = inner.y + inner.height.saturating_sub(1);
        buf.set_line(
            inner.x + 1,
            hy,
            &Line::from(Span::styled(
                "1-4 / Enter Choose Format  Esc Cancel",
                theme::dim_style().bg(Color::Reset),
            )),
            inner.width.saturating_sub(2),
        );
    }
}

// ---------------------------------------------------------------------------
// Sort Menu Modal (`o`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortModalAction {
    None,
    Close,
    Apply(SortOrder),
}

#[derive(Debug, Clone, Default)]
pub struct SortModal {
    pub open: bool,
    pub order: SortOrder,
}

impl SortModal {
    pub fn open_with(&mut self, order: SortOrder) {
        self.order = order;
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SortModalAction {
        if !self.open {
            return SortModalAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('o') => {
                self.open = false;
                SortModalAction::Close
            }
            KeyCode::Char('n') => {
                self.order.key = SortKey::Name;
                self.open = false;
                SortModalAction::Apply(self.order)
            }
            KeyCode::Char('m') => {
                self.order.key = SortKey::Modified;
                self.open = false;
                SortModalAction::Apply(self.order)
            }
            KeyCode::Char('s') => {
                self.order.key = SortKey::Size;
                self.open = false;
                SortModalAction::Apply(self.order)
            }
            KeyCode::Char('k') | KeyCode::Char('t') => {
                self.order.key = SortKey::Kind;
                self.open = false;
                SortModalAction::Apply(self.order)
            }
            KeyCode::Char('r') => {
                self.order.reverse = !self.order.reverse;
                self.open = false;
                SortModalAction::Apply(self.order)
            }
            KeyCode::Char('d') => {
                self.order.dirs_first = !self.order.dirs_first;
                self.open = false;
                SortModalAction::Apply(self.order)
            }
            _ => SortModalAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 24 || area.height < 10 {
            return;
        }
        let popup = centered_fixed_rect(42.min(area.width.saturating_sub(4)), 10, area);
        fill_transparent_popup(popup, buf);

        let block = modal_block(" Sort Order ", theme::MOCHA_LAVENDER);
        let inner = block.inner(popup);
        block.render(popup, buf);

        let rows = [
            ("n", "Name", self.order.key == SortKey::Name),
            ("m", "Modified Time", self.order.key == SortKey::Modified),
            ("s", "Size", self.order.key == SortKey::Size),
            ("t", "Type", self.order.key == SortKey::Kind),
            ("r", "Reverse Order", self.order.reverse),
            ("d", "Directories First", self.order.dirs_first),
        ];

        for (i, (k, label, active)) in rows.iter().enumerate() {
            let y = inner.y + i as u16;
            if y >= inner.y + inner.height {
                break;
            }
            let check = if *active { "● " } else { "○ " };
            let check_color = if *active {
                theme::MOCHA_GREEN
            } else {
                theme::MOCHA_OVERLAY0
            };
            buf.set_line(
                inner.x + 1,
                y,
                &Line::from(vec![
                    Span::styled(
                        format!("[{k}] "),
                        Style::default()
                            .fg(theme::MOCHA_PEACH)
                            .bg(Color::Reset)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(check, Style::default().fg(check_color).bg(Color::Reset)),
                    Span::styled(*label, theme::text_style().bg(Color::Reset)),
                ]),
                inner.width.saturating_sub(2),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Inspector / Spotter Modal (`i`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectorAction {
    None,
    Close,
    OpenSharing,
    OpenBrowser,
    CopyLink,
}

#[derive(Debug, Clone, Default)]
pub struct InspectorModal {
    pub open: bool,
    pub item: Option<DriveItem>,
}

impl InspectorModal {
    pub fn open_for(&mut self, item: DriveItem) {
        self.item = Some(item);
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> InspectorAction {
        if !self.open {
            return InspectorAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('i') => {
                self.open = false;
                InspectorAction::Close
            }
            KeyCode::Char('P') | KeyCode::Char('p') => {
                self.open = false;
                InspectorAction::OpenSharing
            }
            KeyCode::Char('O') | KeyCode::Char('o') => InspectorAction::OpenBrowser,
            KeyCode::Char('c') | KeyCode::Char('y') => InspectorAction::CopyLink,
            _ => InspectorAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, hyperlinks: &mut HyperlinkRegistry) {
        let Some(ref item) = self.item else {
            return;
        };
        if !self.open || area.width < 32 || area.height < 12 {
            return;
        }

        let popup = centered_fixed_rect(
            68.min(area.width.saturating_sub(4)),
            16.min(area.height.saturating_sub(2)),
            area,
        );
        fill_transparent_popup(popup, buf);

        let block = modal_block(" File Inspector ", theme::MOCHA_LAVENDER);
        let inner = block.inner(popup);
        block.render(popup, buf);

        let url = item.browser_url();
        let link_tag = hyperlinks.register(url.clone());

        let rows: Vec<(&str, String)> = vec![
            ("Name", item.name.clone()),
            ("ID", item.id.clone()),
            (
                "Type",
                format!("{} ({})", item.kind_label(), item.mime_type),
            ),
            (
                "Size",
                item.size
                    .map(|s| format!("{} ({} bytes)", format_size(s), s))
                    .unwrap_or_else(|| "—".to_string()),
            ),
            (
                "Modified",
                item.modified_time
                    .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                    .unwrap_or_else(|| "—".to_string()),
            ),
            (
                "Created",
                item.created_time
                    .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                    .unwrap_or_else(|| "—".to_string()),
            ),
            ("Owner", item.owner_display()),
            (
                "Flags",
                format!(
                    "starred={}  shared={}  trashed={}",
                    item.starred, item.shared, item.trashed
                ),
            ),
            (
                "MD5",
                item.md5_checksum.clone().unwrap_or_else(|| "—".to_string()),
            ),
        ];

        let max_w = usize::from(inner.width.saturating_sub(2));
        for (idx, (k, v)) in rows.iter().enumerate() {
            let y = inner.y + idx as u16;
            if y + 3 >= inner.y + inner.height {
                break;
            }
            let val = truncate_to_width(v, max_w.saturating_sub(11));
            buf.set_line(
                inner.x + 1,
                y,
                &Line::from(vec![
                    Span::styled(
                        format!("{k:<10} "),
                        Style::default()
                            .fg(theme::MOCHA_OVERLAY1)
                            .bg(Color::Reset)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(val, theme::text_style().bg(Color::Reset)),
                ]),
                inner.width.saturating_sub(2),
            );
        }

        let link_y = inner.y + (rows.len() as u16).min(inner.height.saturating_sub(3));
        buf.set_line(
            inner.x + 1,
            link_y,
            &Line::from(vec![
                Span::styled(
                    "Link       ",
                    Style::default()
                        .fg(theme::MOCHA_OVERLAY1)
                        .bg(Color::Reset)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    truncate_to_width(&url, max_w.saturating_sub(11)),
                    theme::link_style()
                        .bg(Color::Reset)
                        .underline_color(link_tag),
                ),
            ]),
            inner.width.saturating_sub(2),
        );

        let hy = inner.y + inner.height.saturating_sub(1);
        buf.set_line(
            inner.x + 1,
            hy,
            &Line::from(Span::styled(
                "P Permissions  O Open in Browser  c Copy Link  Esc Close",
                theme::dim_style().bg(Color::Reset),
            )),
            inner.width.saturating_sub(2),
        );
    }
}

// ---------------------------------------------------------------------------
// Sharing & Permissions Modal (`P`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharingAction {
    None,
    Close,
    AddCollaborator {
        file_id: String,
        email: String,
        role: String,
        notify: bool,
    },
    CycleRole {
        file_id: String,
        permission_id: String,
        next_role: String,
    },
    RemovePermission {
        file_id: String,
        permission_id: String,
    },
    CycleAnyoneLink {
        file_id: String,
        current_anyone_perm_id: Option<String>,
        next_role: Option<String>, // None = disable anyone link
    },
    CopyLink(String),
}

#[derive(Debug, Clone, Default)]
pub struct SharingModal {
    pub open: bool,
    pub file_id: String,
    pub file_name: String,
    pub web_link: String,
    pub permissions: Vec<DrivePermission>,
    pub loading: bool,
    pub cursor: usize,
    pub adding: bool,
    pub add_email: ViInput,
    pub add_role_idx: usize, // 0=reader, 1=commenter, 2=writer
    pub add_notify: bool,
    pub error: Option<String>,
}

const SHARE_ROLES: [&str; 3] = ["reader", "commenter", "writer"];
const SHARE_ROLE_LABELS: [&str; 3] = ["Viewer", "Commenter", "Editor"];

impl SharingModal {
    pub fn open_for(&mut self, item: &DriveItem) {
        self.file_id = item.id.clone();
        self.file_name = item.name.clone();
        self.web_link = item.browser_url();
        self.permissions.clear();
        self.loading = true;
        self.cursor = 0;
        self.adding = false;
        self.add_email =
            ViInput::new(false, ViMode::Insert).with_placeholder("collaborator@example.com");
        self.add_role_idx = 0;
        self.add_notify = true;
        self.error = None;
        self.open = true;
    }

    pub fn set_permissions(&mut self, perms: Vec<DrivePermission>) {
        self.permissions = perms;
        self.loading = false;
        self.error = None;
        if self.cursor >= self.permissions.len() {
            self.cursor = self.permissions.len().saturating_sub(1);
        }
    }

    pub fn anyone_permission(&self) -> Option<&DrivePermission> {
        self.permissions.iter().find(|p| p.perm_type == "anyone")
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SharingAction {
        if !self.open {
            return SharingAction::None;
        }
        if self.adding {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            if key.code == KeyCode::Tab {
                self.add_role_idx = (self.add_role_idx + 1) % SHARE_ROLES.len();
                return SharingAction::None;
            }
            if ctrl && key.code == KeyCode::Char('n') {
                self.add_notify = !self.add_notify;
                return SharingAction::None;
            }
            if key.code == KeyCode::Esc && self.add_email.mode() == ViMode::Normal {
                self.adding = false;
                return SharingAction::None;
            }
            match self.add_email.handle_key(key) {
                ViAction::Submit => {
                    let email = self.add_email.text().trim().to_string();
                    if email.is_empty() || !email.contains('@') {
                        self.error = Some("Enter a valid email address".to_string());
                        return SharingAction::None;
                    }
                    self.adding = false;
                    self.loading = true;
                    return SharingAction::AddCollaborator {
                        file_id: self.file_id.clone(),
                        email,
                        role: SHARE_ROLES[self.add_role_idx].to_string(),
                        notify: self.add_notify,
                    };
                }
                ViAction::Escape => {
                    self.adding = false;
                    return SharingAction::None;
                }
                _ => return SharingAction::None,
            }
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                SharingAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.cursor + 1 < self.permissions.len() {
                    self.cursor += 1;
                }
                SharingAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                SharingAction::None
            }
            KeyCode::Char('a') => {
                self.adding = true;
                self.error = None;
                self.add_email.clear();
                self.add_email.set_mode(ViMode::Insert);
                SharingAction::None
            }
            KeyCode::Char('r') => {
                if let Some(perm) = self.permissions.get(self.cursor) {
                    if perm.role == "owner" {
                        self.error = Some("Cannot change owner role".to_string());
                        return SharingAction::None;
                    }
                    let next = match perm.role.as_str() {
                        "reader" => "commenter",
                        "commenter" => "writer",
                        _ => "reader",
                    };
                    self.loading = true;
                    return SharingAction::CycleRole {
                        file_id: self.file_id.clone(),
                        permission_id: perm.id.clone(),
                        next_role: next.to_string(),
                    };
                }
                SharingAction::None
            }
            KeyCode::Char('d') => {
                if let Some(perm) = self.permissions.get(self.cursor) {
                    if perm.role == "owner" {
                        self.error = Some("Cannot remove owner permission".to_string());
                        return SharingAction::None;
                    }
                    self.loading = true;
                    return SharingAction::RemovePermission {
                        file_id: self.file_id.clone(),
                        permission_id: perm.id.clone(),
                    };
                }
                SharingAction::None
            }
            KeyCode::Char('l') => {
                let (cur_id, next_role) = match self.anyone_permission() {
                    None => (None, Some("reader".to_string())),
                    Some(p) => {
                        let next = match p.role.as_str() {
                            "reader" => Some("commenter".to_string()),
                            "commenter" => Some("writer".to_string()),
                            _ => None, // turn off
                        };
                        (Some(p.id.clone()), next)
                    }
                };
                self.loading = true;
                SharingAction::CycleAnyoneLink {
                    file_id: self.file_id.clone(),
                    current_anyone_perm_id: cur_id,
                    next_role,
                }
            }
            KeyCode::Char('y') | KeyCode::Char('c') => {
                SharingAction::CopyLink(self.web_link.clone())
            }
            _ => SharingAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 36 || area.height < 12 {
            return None;
        }
        let popup = centered_rect(72, 70, area);
        fill_transparent_popup(popup, buf);

        let block = modal_block(
            format!(" Sharing — {} ", truncate_to_width(&self.file_name, 42)),
            theme::MOCHA_SAPPHIRE,
        );
        let inner = block.inner(popup);
        block.render(popup, buf);

        let pad_x = inner.x + 1;
        let text_w = inner.width.saturating_sub(2);
        let mut y = inner.y;

        // Anyone-with-link status banner
        let anyone_label = match self.anyone_permission() {
            Some(p) => format!("Anyone with link: {} (press l to cycle)", p.role_display()),
            None => "Restricted: Only people with access (press l to enable link)".to_string(),
        };
        let anyone_color = if self.anyone_permission().is_some() {
            theme::MOCHA_GREEN
        } else {
            theme::MOCHA_SUBTEXT0
        };
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled(
                truncate_to_width(&anyone_label, usize::from(text_w)),
                Style::default()
                    .fg(anyone_color)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            )),
            text_w,
        );
        y += 2;

        // Permissions list
        let bottom_reserve = if self.adding { 5 } else { 3 };
        let list_bottom = (inner.y + inner.height).saturating_sub(bottom_reserve);

        if self.loading && self.permissions.is_empty() {
            buf.set_line(
                pad_x,
                y,
                &Line::from(Span::styled(
                    "Loading permissions…",
                    theme::info_style().bg(Color::Reset),
                )),
                text_w,
            );
        } else if self.permissions.is_empty() {
            buf.set_line(
                pad_x,
                y,
                &Line::from(Span::styled(
                    "No permissions returned.",
                    theme::muted_style().bg(Color::Reset),
                )),
                text_w,
            );
        } else {
            for (idx, perm) in self.permissions.iter().enumerate() {
                if y >= list_bottom {
                    break;
                }
                let is_cur = idx == self.cursor && !self.adding;
                let bg = if is_cur {
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                };
                for x in inner.x..inner.x + inner.width {
                    buf[(x, y)]
                        .set_symbol(" ")
                        .set_style(Style::default().bg(bg));
                }
                let role_str = format!(" [{}] ", perm.role_display());
                let role_color = match perm.role.as_str() {
                    "owner" => theme::MOCHA_MAUVE,
                    "writer" | "organizer" => theme::MOCHA_GREEN,
                    "commenter" => theme::MOCHA_YELLOW,
                    _ => theme::MOCHA_SAPPHIRE,
                };
                let principal = truncate_to_width(
                    &perm.principal_label(),
                    usize::from(text_w).saturating_sub(role_str.width() + 3),
                );
                buf.set_line(
                    pad_x,
                    y,
                    &Line::from(vec![
                        Span::styled(
                            if is_cur { "▸ " } else { "  " },
                            Style::default().fg(theme::MOCHA_LAVENDER).bg(bg),
                        ),
                        Span::styled(principal, Style::default().fg(theme::MOCHA_TEXT).bg(bg)),
                    ]),
                    text_w,
                );
                let rx = inner.x + inner.width.saturating_sub(role_str.width() as u16 + 1);
                buf.set_line(
                    rx,
                    y,
                    &Line::from(Span::styled(
                        role_str,
                        Style::default()
                            .fg(role_color)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    )),
                    inner.width,
                );
                y += 1;
            }
        }

        // Add collaborator inline form
        let mut cursor_pos = None;
        if self.adding {
            let fy = list_bottom;
            let email = self.add_email.text();
            let role_lbl = SHARE_ROLE_LABELS[self.add_role_idx];
            let notify_lbl = if self.add_notify {
                "notify:on"
            } else {
                "notify:off"
            };
            buf.set_line(
                pad_x,
                fy,
                &Line::from(vec![
                    Span::styled(
                        "Add collaborator  Role: ",
                        theme::subtext_style().bg(Color::Reset),
                    ),
                    Span::styled(
                        format!(" {role_lbl} "),
                        Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(theme::MOCHA_GREEN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  {notify_lbl} (Tab role · Ctrl-n notify)"),
                        theme::dim_style().bg(Color::Reset),
                    ),
                ]),
                text_w,
            );
            let iy = fy + 1;
            let shown = if email.is_empty() {
                Span::styled("email@example.com", theme::dim_style().bg(Color::Reset))
            } else {
                Span::styled(email.clone(), theme::text_style().bg(Color::Reset))
            };
            buf.set_line(
                pad_x,
                iy,
                &Line::from(vec![
                    Span::styled(
                        "│ ",
                        Style::default().fg(theme::MOCHA_LAVENDER).bg(Color::Reset),
                    ),
                    shown,
                ]),
                text_w,
            );
            cursor_pos = Some((pad_x + 2 + self.add_email.cursor().1 as u16, iy));
        }

        if let Some(ref err) = self.error {
            let ey = inner.y + inner.height.saturating_sub(2);
            buf.set_line(
                pad_x,
                ey,
                &Line::from(Span::styled(
                    truncate_to_width(err, usize::from(text_w)),
                    theme::error_style().bg(Color::Reset),
                )),
                text_w,
            );
        }

        let hy = inner.y + inner.height.saturating_sub(1);
        let hint = if self.adding {
            "Enter Add  Tab Cycle Role  Ctrl-n Notify  Esc Back"
        } else {
            "a Add  r Cycle Role  d Remove  l Anyone Link  y Copy Link  Esc Close"
        };
        buf.set_line(
            pad_x,
            hy,
            &Line::from(Span::styled(
                truncate_to_width(hint, usize::from(text_w)),
                theme::dim_style().bg(Color::Reset),
            )),
            text_w,
        );

        cursor_pos
    }
}

// ---------------------------------------------------------------------------
// Full-Screen File Viewer Modal (`Enter`/`l` on non-Workspace files)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerAction {
    None,
    Close,
    EditExternal,
    Download,
    OpenLinks,
    OpenBrowser,
}

#[derive(Debug, Clone, Default)]
pub struct ViewerModal {
    pub open: bool,
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    pub loading: bool,
}

impl ViewerModal {
    pub fn open_loading(&mut self, title: String) {
        self.title = title;
        self.lines.clear();
        self.scroll = 0;
        self.loading = true;
        self.open = true;
    }

    pub fn set_content(&mut self, lines: Vec<String>) {
        self.lines = lines;
        self.scroll = 0;
        self.loading = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ViewerAction {
        if !self.open {
            return ViewerAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                ViewerAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1);
                ViewerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
                ViewerAction::None
            }
            KeyCode::Char('d') if ctrl => {
                self.scroll = self.scroll.saturating_add(16);
                ViewerAction::None
            }
            KeyCode::Char('u') if ctrl => {
                self.scroll = self.scroll.saturating_sub(16);
                ViewerAction::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(20);
                ViewerAction::None
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(20);
                ViewerAction::None
            }
            KeyCode::Char('g') => {
                self.scroll = 0;
                ViewerAction::None
            }
            KeyCode::Char('G') => {
                self.scroll = self.lines.len().saturating_sub(1);
                ViewerAction::None
            }
            KeyCode::Char('e') => {
                self.open = false;
                ViewerAction::EditExternal
            }
            KeyCode::Char('s') => {
                self.open = false;
                ViewerAction::Download
            }
            KeyCode::Char('O') => ViewerAction::OpenLinks,
            KeyCode::Char('B') => ViewerAction::OpenBrowser,
            _ => ViewerAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 28 || area.height < 10 {
            return;
        }
        let popup = centered_rect(88, 86, area);
        fill_transparent_popup(popup, buf);

        let block = modal_block(
            format!(" {} ", truncate_to_width(&self.title, 54)),
            theme::MOCHA_LAVENDER,
        );
        let inner = block.inner(popup);
        block.render(popup, buf);

        let body_h = usize::from(inner.height.saturating_sub(2));
        if self.loading {
            buf.set_line(
                inner.x + 1,
                inner.y,
                &Line::from(Span::styled(
                    "Loading file…",
                    theme::info_style().bg(Color::Reset),
                )),
                inner.width.saturating_sub(2),
            );
        } else {
            let max_scroll = self.lines.len().saturating_sub(body_h);
            let scroll = self.scroll.min(max_scroll);
            let max_w = usize::from(inner.width.saturating_sub(2));
            for (idx, line) in self.lines.iter().skip(scroll).take(body_h).enumerate() {
                let num = format!("{:>4} ", scroll + idx + 1);
                let clean = line.replace('\t', "    ");
                let text = truncate_to_width(&clean, max_w.saturating_sub(num.len()));
                buf.set_line(
                    inner.x + 1,
                    inner.y + idx as u16,
                    &Line::from(vec![
                        Span::styled(num, theme::dim_style().bg(Color::Reset)),
                        Span::styled(text, theme::text_style().bg(Color::Reset)),
                    ]),
                    inner.width.saturating_sub(2),
                );
            }
        }

        let hy = inner.y + inner.height.saturating_sub(1);
        buf.set_line(
            inner.x + 1,
            hy,
            &Line::from(Span::styled(
                "j/k Scroll  Ctrl-d/u Page  e Edit in $EDITOR  s Download  O Links  B Browser  Esc Close",
                theme::dim_style().bg(Color::Reset),
            )),
            inner.width.saturating_sub(2),
        );
    }
}

// ---------------------------------------------------------------------------
// Background Tasks Modal (`w`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TasksAction {
    None,
    Close,
    ClearFinished,
}

#[derive(Debug, Clone, Default)]
pub struct TasksModal {
    pub open: bool,
    pub scroll: usize,
}

impl TasksModal {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.scroll = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> TasksAction {
        if !self.open {
            return TasksAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('w') => {
                self.open = false;
                TasksAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1);
                TasksAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
                TasksAction::None
            }
            KeyCode::Char('c') => TasksAction::ClearFinished,
            _ => TasksAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, tasks: &[TaskEntry]) {
        if !self.open || area.width < 32 || area.height < 10 {
            return;
        }
        let popup = centered_rect(72, 62, area);
        fill_transparent_popup(popup, buf);

        let block = modal_block(" Background Tasks ", theme::MOCHA_TEAL);
        let inner = block.inner(popup);
        block.render(popup, buf);

        let body_h = usize::from(inner.height.saturating_sub(2));
        if tasks.is_empty() {
            buf.set_line(
                inner.x + 1,
                inner.y,
                &Line::from(Span::styled(
                    "No background tasks yet.",
                    theme::muted_style().bg(Color::Reset),
                )),
                inner.width.saturating_sub(2),
            );
        } else {
            let max_w = usize::from(inner.width.saturating_sub(2));
            for (idx, t) in tasks
                .iter()
                .rev()
                .skip(self.scroll)
                .take(body_h)
                .enumerate()
            {
                let (badge, color) = match &t.status {
                    TaskStatus::Running { progress_pct } => (
                        match progress_pct {
                            Some(p) => format!("[{:>3}%]", p),
                            None => "[ .. ]".to_string(),
                        },
                        theme::MOCHA_TEAL,
                    ),
                    TaskStatus::Done => ("[DONE]".to_string(), theme::MOCHA_GREEN),
                    TaskStatus::Failed(_) => ("[FAIL]".to_string(), theme::MOCHA_RED),
                };
                let summary = match &t.status {
                    TaskStatus::Failed(err) => format!("{}: {} — {}", t.kind.label(), t.label, err),
                    _ => format!("{}: {} ({})", t.kind.label(), t.label, t.detail),
                };
                buf.set_line(
                    inner.x + 1,
                    inner.y + idx as u16,
                    &Line::from(vec![
                        Span::styled(
                            format!("{badge} "),
                            Style::default()
                                .fg(color)
                                .bg(Color::Reset)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            truncate_to_width(&summary, max_w.saturating_sub(badge.len() + 1)),
                            theme::text_style().bg(Color::Reset),
                        ),
                    ]),
                    inner.width.saturating_sub(2),
                );
            }
        }

        let hy = inner.y + inner.height.saturating_sub(1);
        buf.set_line(
            inner.x + 1,
            hy,
            &Line::from(Span::styled(
                "j/k Scroll  c Clear Finished  w/Esc Close",
                theme::dim_style().bg(Color::Reset),
            )),
            inner.width.saturating_sub(2),
        );
    }
}

// ---------------------------------------------------------------------------
// Confirm Modal (Permanent Delete `D` & `$EDITOR` Conflict Resolution)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmKind {
    PermanentDelete {
        items: Vec<(String, String)>, // (id, name)
    },
    EditConflict {
        file_id: String,
        file_name: String,
        parent_id: String,
        mime_type: String,
        local_path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    None,
    Cancel,
    ConfirmDelete(Vec<(String, String)>),
    ConflictOverwrite {
        file_id: String,
        file_name: String,
        mime_type: String,
        local_path: PathBuf,
    },
    ConflictSaveCopy {
        parent_id: String,
        file_name: String,
        local_path: PathBuf,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ConfirmModal {
    pub open: bool,
    pub kind: Option<ConfirmKind>,
    pub title: String,
    pub message: String,
}

impl ConfirmModal {
    pub fn open_permanent_delete(&mut self, items: Vec<(String, String)>) {
        let msg = if items.len() == 1 {
            format!(
                "Permanently delete \"{}\"? This cannot be undone.",
                items[0].1
            )
        } else {
            format!(
                "Permanently delete {} selected items? This cannot be undone.",
                items.len()
            )
        };
        self.title = " Permanent Delete ".to_string();
        self.message = msg;
        self.kind = Some(ConfirmKind::PermanentDelete { items });
        self.open = true;
    }

    pub fn open_edit_conflict(
        &mut self,
        file_id: String,
        file_name: String,
        parent_id: String,
        mime_type: String,
        local_path: PathBuf,
    ) {
        self.title = " Sync Conflict Detected ".to_string();
        self.message = format!(
            "\"{file_name}\" was modified remotely while you edited it.\nOverwrite remote, upload as a new copy, or keep local file only?"
        );
        self.kind = Some(ConfirmKind::EditConflict {
            file_id,
            file_name,
            parent_id,
            mime_type,
            local_path,
        });
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ConfirmAction {
        if !self.open {
            return ConfirmAction::None;
        }
        let Some(kind) = self.kind.clone() else {
            self.open = false;
            return ConfirmAction::Cancel;
        };
        match kind {
            ConfirmKind::PermanentDelete { items } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                    self.open = false;
                    ConfirmAction::Cancel
                }
                KeyCode::Char('y') | KeyCode::Char('D') | KeyCode::Enter => {
                    self.open = false;
                    ConfirmAction::ConfirmDelete(items)
                }
                _ => ConfirmAction::None,
            },
            ConfirmKind::EditConflict {
                file_id,
                file_name,
                parent_id,
                mime_type,
                local_path,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('k') | KeyCode::Char('q') => {
                    self.open = false;
                    ConfirmAction::Cancel
                }
                KeyCode::Char('o') => {
                    self.open = false;
                    ConfirmAction::ConflictOverwrite {
                        file_id,
                        file_name,
                        mime_type,
                        local_path,
                    }
                }
                KeyCode::Char('n') | KeyCode::Enter => {
                    self.open = false;
                    ConfirmAction::ConflictSaveCopy {
                        parent_id,
                        file_name,
                        local_path,
                    }
                }
                _ => ConfirmAction::None,
            },
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 32 || area.height < 8 {
            return;
        }
        let popup = centered_fixed_rect(58.min(area.width.saturating_sub(4)), 9, area);
        fill_transparent_popup(popup, buf);

        let border = match self.kind {
            Some(ConfirmKind::PermanentDelete { .. }) => theme::MOCHA_RED,
            _ => theme::MOCHA_YELLOW,
        };
        let block = modal_block(self.title.clone(), border);
        let inner = block.inner(popup);
        block.render(popup, buf);

        let footer = match self.kind {
            Some(ConfirmKind::PermanentDelete { .. }) => {
                "[y/Enter] Delete Permanently   [Esc] Cancel"
            }
            _ => "[o] Overwrite Remote   [n/Enter] Upload Copy   [Esc] Keep Local",
        };

        let mut lines: Vec<Line<'static>> = self
            .message
            .lines()
            .map(|l| {
                Line::from(Span::styled(
                    l.to_string(),
                    theme::text_style().bg(Color::Reset),
                ))
            })
            .collect();
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            footer,
            Style::default()
                .fg(border)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        )));

        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_modal_create_cycles_types_and_submits() {
        let mut pm = PromptModal::default();
        pm.open_prompt(
            PromptKind::Create {
                kind: CreateKind::Auto,
            },
            "Create",
            "Enter name",
            "Design Doc",
            "name",
        );
        pm.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(
            pm.kind,
            PromptKind::Create {
                kind: CreateKind::Folder
            }
        );
        let act = pm.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            act,
            PromptAction::Submit {
                kind: PromptKind::Create {
                    kind: CreateKind::Folder
                },
                value: "Design Doc".to_string()
            }
        );
    }

    #[test]
    fn confirm_modal_handles_permanent_delete_and_conflict() {
        let mut cm = ConfirmModal::default();
        cm.open_permanent_delete(vec![("id1".into(), "secret.pdf".into())]);
        assert_eq!(
            cm.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            ConfirmAction::ConfirmDelete(vec![("id1".into(), "secret.pdf".into())])
        );
    }
}
