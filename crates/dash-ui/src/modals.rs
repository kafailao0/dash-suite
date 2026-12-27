//! Floating modal widgets: Help, Exit/Restart, Discard Changes, and Link Picker.

use std::collections::HashSet;
use std::process::{Command, Stdio};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};
use regex::Regex;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::terminal;
use crate::theme;

/// Process exit code signaling the wrapper script / supervisor to restart the app.
pub const EXIT_CODE_RESTART: i32 = 75;

/// Compute a centered percentage-sized [`Rect`] inside `area`.
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let w = (u32::from(area.width) * u32::from(percent_x.min(100)) / 100) as u16;
    let h = (u32::from(area.height) * u32::from(percent_y.min(100)) / 100) as u16;
    centered_fixed_rect(w.max(1), h.max(1), area)
}

/// Compute a centered fixed-size [`Rect`] clamped to `area`.
pub fn centered_fixed_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

// ---------------------------------------------------------------------------
// Searchable Help Modal
// ---------------------------------------------------------------------------

/// A single keybinding entry shown in [`HelpModal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpEntry {
    pub key: String,
    pub description: String,
}

impl HelpEntry {
    pub fn new(key: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            description: description.into(),
        }
    }
}

/// A titled group of [`HelpEntry`] items shown in [`HelpModal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpSection {
    pub title: String,
    pub entries: Vec<HelpEntry>,
}

impl HelpSection {
    pub fn new(title: impl Into<String>, entries: Vec<HelpEntry>) -> Self {
        Self {
            title: title.into(),
            entries,
        }
    }
}

/// Searchable floating Help modal (`?` open/close, `/` filter, `j/k` scroll, `Esc` clear/close).
#[derive(Debug, Clone, Default)]
pub struct HelpModal {
    pub open: bool,
    pub sections: Vec<HelpSection>,
    pub filter: String,
    pub filtering: bool,
    pub scroll: usize,
}

impl HelpModal {
    pub fn new(sections: Vec<HelpSection>) -> Self {
        Self {
            open: false,
            sections,
            filter: String::new(),
            filtering: false,
            scroll: 0,
        }
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if !self.open {
            self.filtering = false;
            self.scroll = 0;
        }
    }

    /// Handle a key event. Returns `true` if the modal consumed the event.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if !self.open {
            if key.code == KeyCode::Char('?') {
                self.open = true;
                self.scroll = 0;
                return true;
            }
            return false;
        }

        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                    self.scroll = 0;
                }
                KeyCode::Enter => {
                    self.filtering = false;
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.scroll = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.filter.push(c);
                    self.scroll = 0;
                }
                _ => {}
            }
            return true;
        }

        match key.code {
            KeyCode::Char('?') | KeyCode::Char('q') => {
                self.open = false;
                self.filtering = false;
            }
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.scroll = 0;
                } else {
                    self.open = false;
                }
            }
            KeyCode::Char('/') => {
                self.filtering = true;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
            }
            KeyCode::Char('g') => {
                self.scroll = 0;
            }
            KeyCode::Char('G') => {
                self.scroll = self.filtered_lines().len().saturating_sub(1);
            }
            _ => {}
        }
        true
    }

    fn filtered_lines(&self) -> Vec<Line<'static>> {
        let needle = self.filter.to_lowercase();
        let key_col_w = self
            .sections
            .iter()
            .flat_map(|s| s.entries.iter())
            .map(|e| e.key.width())
            .max()
            .unwrap_or(12)
            .max(12)
            + 2;
        let mut lines = Vec::new();

        for section in &self.sections {
            let matching: Vec<&HelpEntry> = section
                .entries
                .iter()
                .filter(|e| {
                    needle.is_empty()
                        || e.key.to_lowercase().contains(&needle)
                        || e.description.to_lowercase().contains(&needle)
                        || section.title.to_lowercase().contains(&needle)
                })
                .collect();

            if matching.is_empty() {
                continue;
            }

            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(
                section.title.clone(),
                theme::heading_style(),
            )));
            for entry in matching {
                let pad = key_col_w.saturating_sub(entry.key.width()).max(2);
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {}{}", entry.key, " ".repeat(pad)),
                        theme::key_hint_style(),
                    ),
                    Span::styled(entry.description.clone(), theme::text_style()),
                ]));
            }
        }

        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                "No matching keybindings.",
                theme::muted_style(),
            )));
        }

        lines
    }

    /// Render the floating help modal centered within `area`.
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 10 || area.height < 6 {
            return;
        }
        let popup = centered_rect(72, 78, area);
        Clear.render(popup, buf);

        let title = if self.filtering {
            format!(" Help — Filter: {}▏ ", self.filter)
        } else if !self.filter.is_empty() {
            format!(" Help — Filter: {} (Esc to clear) ", self.filter)
        } else {
            " Help (/ filter · j/k scroll · ? or Esc close) ".to_string()
        };

        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let lines = self.filtered_lines();
        let max_scroll = lines.len().saturating_sub(usize::from(inner.height));
        let scroll = self.scroll.min(max_scroll) as u16;

        Paragraph::new(lines)
            .style(theme::modal_bg_style())
            .scroll((scroll, 0))
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Exit / Restart Modal
// ---------------------------------------------------------------------------

/// Action chosen in [`ExitModal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitAction {
    None,
    Cancel,
    Quit,
    /// Restart by exiting with [`EXIT_CODE_RESTART`] (75).
    Restart,
}

/// Floating Exit / Restart confirmation modal.
#[derive(Debug, Clone, Default)]
pub struct ExitModal {
    pub open: bool,
    /// 0 = Quit, 1 = Restart, 2 = Cancel
    pub selected: usize,
}

impl ExitModal {
    pub fn open(&mut self) {
        self.open = true;
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ExitAction {
        if !self.open {
            return ExitAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('c') => {
                self.open = false;
                ExitAction::Cancel
            }
            KeyCode::Char('q') | KeyCode::Char('y') => {
                self.open = false;
                ExitAction::Quit
            }
            KeyCode::Char('r') => {
                self.open = false;
                ExitAction::Restart
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                self.selected = (self.selected + 2) % 3;
                ExitAction::None
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                self.selected = (self.selected + 1) % 3;
                ExitAction::None
            }
            KeyCode::Enter => {
                self.open = false;
                match self.selected {
                    0 => ExitAction::Quit,
                    1 => ExitAction::Restart,
                    _ => ExitAction::Cancel,
                }
            }
            _ => ExitAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 20 || area.height < 5 {
            return;
        }
        let popup = centered_fixed_rect(48, 7, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Exit ")
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let btn = |label: &str, idx: usize| -> Span<'static> {
            let style = if self.selected == idx {
                Style::default()
                    .bg(theme::MOCHA_LAVENDER)
                    .fg(theme::MOCHA_CRUST)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::subtext_style()
            };
            Span::styled(format!(" {label} "), style)
        };

        let lines = vec![
            Line::from(Span::styled(
                "Quit or restart the application?",
                theme::text_style(),
            )),
            Line::default(),
            Line::from(vec![
                btn("[q] Quit", 0),
                Span::raw("  "),
                btn("[r] Restart", 1),
                Span::raw("  "),
                btn("[Esc] Cancel", 2),
            ]),
        ];

        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Discard Changes Modal
// ---------------------------------------------------------------------------

/// Action chosen in [`DiscardModal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscardAction {
    None,
    Discard,
    Cancel,
}

/// Floating Discard Changes confirmation modal.
#[derive(Debug, Clone)]
pub struct DiscardModal {
    pub open: bool,
    pub message: String,
    /// 0 = Cancel, 1 = Discard
    pub selected: usize,
}

impl Default for DiscardModal {
    fn default() -> Self {
        Self {
            open: false,
            message: "Discard unsaved changes?".to_string(),
            selected: 0,
        }
    }
}

impl DiscardModal {
    pub fn open_with_message(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.selected = 0;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DiscardAction {
        if !self.open {
            return DiscardAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('c') => {
                self.open = false;
                DiscardAction::Cancel
            }
            KeyCode::Char('d') | KeyCode::Char('y') => {
                self.open = false;
                DiscardAction::Discard
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('h')
            | KeyCode::Char('l')
            | KeyCode::Tab
            | KeyCode::BackTab => {
                self.selected = 1 - self.selected;
                DiscardAction::None
            }
            KeyCode::Enter => {
                self.open = false;
                if self.selected == 1 {
                    DiscardAction::Discard
                } else {
                    DiscardAction::Cancel
                }
            }
            _ => DiscardAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 20 || area.height < 5 {
            return;
        }
        let popup = centered_fixed_rect(48, 7, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Discard Changes ")
            .borders(Borders::ALL)
            .border_style(theme::warning_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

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
            Line::from(Span::styled(self.message.clone(), theme::text_style())),
            Line::default(),
            Line::from(vec![
                btn("[Esc] Cancel", 0, false),
                Span::raw("  "),
                btn("[d] Discard", 1, true),
            ]),
        ];

        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Generic Link Picker Modal
// ---------------------------------------------------------------------------

/// A link entry displayed in [`LinkPickerModal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkItem {
    pub label: String,
    pub url: String,
}

impl LinkItem {
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            url: url.into(),
        }
    }
}

/// Action returned by [`LinkPickerModal::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkPickerAction {
    None,
    Close,
    Open(String),
    Copy(String),
}

/// Outcome of [`open_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenUrlStatus {
    /// Successfully spawned the URL opener command.
    Opened { command: String },
    /// Opener command was unavailable (e.g., headless SSH); caller can show a clean toast.
    Fallback { url: String, reason: String },
}

/// Generic floating Link Picker modal.
///
/// Deduplicates `https?://` and OSC 8 URLs; supports `j/k` selection, `1`-`9` quick-open,
/// `Enter` open, `y` copy via OSC 52, and `Esc` close.
#[derive(Debug, Clone, Default)]
pub struct LinkPickerModal {
    pub open: bool,
    pub links: Vec<LinkItem>,
    pub selected: usize,
    pub scroll: usize,
}

impl LinkPickerModal {
    /// Extract and deduplicate `https?://` URLs from `text` merged with `osc8_links`.
    ///
    /// Preserves first-seen order and prefers non-empty labels from `osc8_links`.
    pub fn extract_links(text: &str, osc8_links: &[LinkItem]) -> Vec<LinkItem> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<LinkItem> = Vec::new();

        // 1. Add OSC 8 links first (they usually carry richer anchor text)
        for item in osc8_links {
            let clean = trim_trailing_url_punct(item.url.trim());
            if clean.is_empty() {
                continue;
            }
            if seen.insert(clean.to_string()) {
                let label = if item.label.trim().is_empty() {
                    clean.to_string()
                } else {
                    item.label.trim().to_string()
                };
                out.push(LinkItem {
                    label,
                    url: clean.to_string(),
                });
            }
        }

        // 2. Scan plain text for `http://` and `https://` URLs
        let re = Regex::new(r#"https?://[^\s<>"'`]+"#).expect("valid URL regex");
        for m in re.find_iter(text) {
            let clean = trim_trailing_url_punct(m.as_str());
            if clean.is_empty() {
                continue;
            }
            if seen.insert(clean.to_string()) {
                out.push(LinkItem {
                    label: clean.to_string(),
                    url: clean.to_string(),
                });
            }
        }

        out
    }

    /// Open the modal populated with deduplicated links.
    pub fn open_with_links(&mut self, links: Vec<LinkItem>) {
        self.links = links;
        self.selected = 0;
        self.scroll = 0;
        self.open = true;
    }

    /// Open the modal by extracting links from plain text and OSC 8 link metadata.
    pub fn open_from_sources(&mut self, text: &str, osc8_links: &[LinkItem]) {
        let links = Self::extract_links(text, osc8_links);
        self.open_with_links(links);
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Handle a key event. For `y`, callers may either handle [`LinkPickerAction::Copy`]
    /// or call [`terminal::copy_to_clipboard`] directly.
    pub fn handle_key(&mut self, key: KeyEvent) -> LinkPickerAction {
        if !self.open {
            return LinkPickerAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                LinkPickerAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.links.is_empty() && self.selected + 1 < self.links.len() {
                    self.selected += 1;
                }
                LinkPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                LinkPickerAction::None
            }
            KeyCode::Enter => {
                if let Some(item) = self.links.get(self.selected) {
                    let url = item.url.clone();
                    self.open = false;
                    LinkPickerAction::Open(url)
                } else {
                    LinkPickerAction::None
                }
            }
            KeyCode::Char('y') => {
                if let Some(item) = self.links.get(self.selected) {
                    let url = item.url.clone();
                    let _ = terminal::copy_to_clipboard(&url);
                    self.open = false;
                    LinkPickerAction::Copy(url)
                } else {
                    LinkPickerAction::None
                }
            }
            KeyCode::Char(c @ '1'..='9') => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(item) = self.links.get(idx) {
                    let url = item.url.clone();
                    self.open = false;
                    LinkPickerAction::Open(url)
                } else {
                    LinkPickerAction::None
                }
            }
            _ => LinkPickerAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 20 || area.height < 6 {
            return;
        }
        let popup = centered_rect(76, 70, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Links (j/k select · 1-9/Enter open · y copy · Esc close) ")
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        if self.links.is_empty() {
            Paragraph::new("No links found.")
                .style(theme::muted_style())
                .render(inner, buf);
            return;
        }

        let visible_rows = usize::from(inner.height);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible_rows {
            self.scroll = self.selected + 1 - visible_rows;
        }

        let max_row_w = usize::from(inner.width).saturating_sub(1);
        let lines: Vec<Line<'static>> = self
            .links
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(visible_rows)
            .map(|(idx, item)| {
                let num = if idx < 9 {
                    format!("[{}] ", idx + 1)
                } else {
                    "    ".to_string()
                };
                let is_sel = idx == self.selected;
                let row_style = if is_sel {
                    theme::cursor_row_style()
                } else {
                    theme::modal_bg_style()
                };

                let mut spans = vec![Span::styled(num.clone(), theme::key_hint_style())];
                let remaining = max_row_w.saturating_sub(num.width());
                if item.label != item.url {
                    let sep = " — ";
                    let sep_w = sep.width();
                    if item.label.width() + sep_w + item.url.width() <= remaining {
                        spans.push(Span::styled(item.label.clone(), row_style));
                        spans.push(Span::styled(sep, theme::muted_style()));
                        spans.push(Span::styled(item.url.clone(), theme::link_style()));
                    } else if remaining > sep_w + 4 {
                        let max_label = (remaining / 2)
                            .max(8)
                            .min(remaining.saturating_sub(sep_w + 4));
                        let label_display = truncate_with_ellipsis(&item.label, max_label);
                        let url_budget = remaining.saturating_sub(label_display.width() + sep_w);
                        let url_display = truncate_with_ellipsis(&item.url, url_budget);
                        spans.push(Span::styled(label_display, row_style));
                        spans.push(Span::styled(sep, theme::muted_style()));
                        spans.push(Span::styled(url_display, theme::link_style()));
                    } else {
                        spans.push(Span::styled(
                            truncate_with_ellipsis(&item.label, remaining),
                            row_style,
                        ));
                    }
                } else {
                    spans.push(Span::styled(
                        truncate_with_ellipsis(&item.url, remaining),
                        theme::link_style(),
                    ));
                }
                Line::from(spans).style(row_style)
            })
            .collect();

        Paragraph::new(lines)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

fn truncate_with_ellipsis(s: &str, max_width: usize) -> String {
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let target = max_width - 1;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > target {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

fn trim_trailing_url_punct(url: &str) -> &str {
    url.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '>'])
}

/// Open `url` using a user-configured command, Kitty/`kitty-mux` `OSC 1337 SetUserVar=open_url`
/// (when running under `kmux` or headless Kitty SSH so the URL opens in the user's local browser),
/// or the platform default (`xdg-open` / `open`).
///
/// If `open_command` contains `{url}`, it is substituted; otherwise `url` is appended as an
/// argument. Returns [`OpenUrlStatus::Fallback`] cleanly if no opener is available (for example
/// in a headless non-Kitty SSH session).
pub fn open_url(url: &str, open_command: Option<&str>) -> OpenUrlStatus {
    let explicit_cmd = open_command.map(str::trim).filter(|s| !s.is_empty());

    // When no explicit open_command is configured and we are inside kitty-mux (or remote Kitty SSH),
    // emit a one-shot OSC 1337 `SetUserVar=open_url` so Kitty opens the URL in the local browser.
    if explicit_cmd.is_none() && terminal::should_use_kitty_open_url(url) {
        return match terminal::open_url_via_kitty_stdout(url) {
            Ok(()) => OpenUrlStatus::Opened {
                command: "kitty-osc1337".to_string(),
            },
            Err(err) => OpenUrlStatus::Fallback {
                url: url.to_string(),
                reason: format!("kitty-osc1337: {err}"),
            },
        };
    }

    #[cfg(target_os = "linux")]
    if explicit_cmd.is_none() {
        let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !has_display {
            return OpenUrlStatus::Fallback {
                url: url.to_string(),
                reason: "no DISPLAY or WAYLAND_DISPLAY available".to_string(),
            };
        }
    }

    let default_cmd = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };

    let cmd_str = explicit_cmd.unwrap_or(default_cmd);

    let parts: Vec<String> = cmd_str.split_whitespace().map(ToOwned::to_owned).collect();
    let Some((program, rest)) = parts.split_first() else {
        return OpenUrlStatus::Fallback {
            url: url.to_string(),
            reason: "empty open command".to_string(),
        };
    };

    let mut has_placeholder = false;
    let mut args: Vec<String> = rest
        .iter()
        .map(|arg| {
            if arg.contains("{url}") {
                has_placeholder = true;
                arg.replace("{url}", url)
            } else {
                arg.clone()
            }
        })
        .collect();

    if !has_placeholder {
        args.push(url.to_string());
    }

    match Command::new(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => OpenUrlStatus::Opened {
            command: program.clone(),
        },
        Err(err) => OpenUrlStatus::Fallback {
            url: url.to_string(),
            reason: format!("{program}: {err}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn link_picker_deduplicates_plain_and_osc8_urls() {
        let osc8 = vec![
            LinkItem::new("Docs", "https://example.com/docs"),
            LinkItem::new("Dup", "https://example.com/docs"),
        ];
        let text = "Check https://example.com/docs. Also see https://example.org/test, and http://example.net/a)";
        let links = LinkPickerModal::extract_links(text, &osc8);

        assert_eq!(links.len(), 3);
        assert_eq!(links[0].label, "Docs");
        assert_eq!(links[0].url, "https://example.com/docs");
        assert_eq!(links[1].url, "https://example.org/test");
        assert_eq!(links[2].url, "http://example.net/a");
    }

    #[test]
    fn link_picker_quick_open_and_navigation() {
        let mut picker = LinkPickerModal::default();
        picker.open_with_links(vec![
            LinkItem::new("One", "https://one.example"),
            LinkItem::new("Two", "https://two.example"),
        ]);

        assert_eq!(
            picker.handle_key(key(KeyCode::Char('2'))),
            LinkPickerAction::Open("https://two.example".to_string())
        );
        assert!(!picker.open);
    }

    #[test]
    fn exit_modal_returns_restart_and_quit_actions() {
        let mut modal = ExitModal::default();
        modal.open();
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('r'))),
            ExitAction::Restart
        );
        assert_eq!(EXIT_CODE_RESTART, 75);

        modal.open();
        assert_eq!(modal.handle_key(key(KeyCode::Char('q'))), ExitAction::Quit);
    }

    #[test]
    fn help_modal_filter_and_escape_flow() {
        let mut modal = HelpModal::new(vec![HelpSection::new(
            "Navigation",
            vec![
                HelpEntry::new("j/k", "Move cursor"),
                HelpEntry::new("c", "Compose message"),
            ],
        )]);
        assert!(modal.handle_key(key(KeyCode::Char('?'))));
        assert!(modal.open);

        modal.handle_key(key(KeyCode::Char('/')));
        modal.handle_key(key(KeyCode::Char('c')));
        modal.handle_key(key(KeyCode::Enter));
        assert_eq!(modal.filter, "c");
        assert!(!modal.filtering);

        // First Esc clears filter, keeps modal open
        modal.handle_key(key(KeyCode::Esc));
        assert!(modal.open);
        assert!(modal.filter.is_empty());

        // Second Esc closes modal
        modal.handle_key(key(KeyCode::Esc));
        assert!(!modal.open);
    }

    #[test]
    fn open_url_returns_clean_fallback_for_missing_binary() {
        let status = open_url(
            "https://example.com",
            Some("definitely-nonexistent-opener-xyz"),
        );
        assert!(matches!(status, OpenUrlStatus::Fallback { .. }));
    }

    #[test]
    fn modals_render_with_transparent_reset_background() {
        let area = Rect::new(0, 0, 60, 20);

        // HelpModal
        let mut help = HelpModal::new(vec![HelpSection::new(
            "Nav",
            vec![HelpEntry::new("j/k", "Move")],
        )]);
        help.open = true;
        let mut buf = Buffer::empty(area);
        help.render(area, &mut buf);
        let popup = centered_rect(72, 78, area);
        assert_eq!(buf[(popup.x, popup.y)].bg, ratatui::style::Color::Reset);
        assert_eq!(
            buf[(popup.x + 1, popup.y + 1)].bg,
            ratatui::style::Color::Reset
        );

        // ExitModal
        let mut exit = ExitModal::default();
        exit.open();
        let mut buf = Buffer::empty(area);
        exit.render(area, &mut buf);
        let popup = centered_fixed_rect(48, 7, area);
        assert_eq!(buf[(popup.x, popup.y)].bg, ratatui::style::Color::Reset);
        assert_eq!(
            buf[(popup.x + 1, popup.y + 1)].bg,
            ratatui::style::Color::Reset
        );

        // DiscardModal
        let mut discard = DiscardModal::default();
        discard.open_with_message("Discard draft?");
        let mut buf = Buffer::empty(area);
        discard.render(area, &mut buf);
        let popup = centered_fixed_rect(48, 7, area);
        assert_eq!(buf[(popup.x, popup.y)].bg, ratatui::style::Color::Reset);
        assert_eq!(
            buf[(popup.x + 1, popup.y + 1)].bg,
            ratatui::style::Color::Reset
        );

        // LinkPickerModal
        let mut picker = LinkPickerModal::default();
        picker.open_with_links(vec![
            LinkItem::new("One", "https://one.example"),
            LinkItem::new("Two", "https://two.example"),
        ]);
        let mut buf = Buffer::empty(area);
        picker.render(area, &mut buf);
        let popup = centered_rect(76, 70, area);
        assert_eq!(buf[(popup.x, popup.y)].bg, ratatui::style::Color::Reset);
        // Unselected second row should have transparent Reset background
        assert_eq!(
            buf[(popup.x + 1, popup.y + 2)].bg,
            ratatui::style::Color::Reset
        );
    }

    #[test]
    fn help_modal_pads_long_keys_without_colliding_with_descriptions() {
        let modal = HelpModal::new(vec![HelpSection::new(
            "Navigation",
            vec![
                HelpEntry::new("1-8 / Tab / h,l", "Switch inbox tabs"),
                HelpEntry::new("x / Ctrl-x / X", "Toggle select / select all"),
                HelpEntry::new("j/k", "Move"),
            ],
        )]);

        let lines = modal.filtered_lines();
        // Line 0 is section heading; lines 1..=3 are entries
        for line in &lines[1..] {
            let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            assert!(
                rendered.contains("  Switch inbox tabs")
                    || rendered.contains("  Toggle select / select all")
                    || rendered.contains("  Move"),
                "expected at least 2 spaces between key and description in: {rendered:?}"
            );
        }
        // Check that all descriptions start at the same column
        let desc_cols: Vec<usize> = lines[1..]
            .iter()
            .map(|l| l.spans[0].content.width())
            .collect();
        assert_eq!(desc_cols[0], desc_cols[1]);
        assert_eq!(desc_cols[1], desc_cols[2]);
    }

    #[test]
    fn link_picker_truncates_long_urls_with_ellipsis_and_right_margin() {
        let area = Rect::new(0, 0, 50, 12);
        let mut picker = LinkPickerModal::default();
        picker.open_with_links(vec![LinkItem::new(
            "https://example.com/very/long/tracking/url/that/exceeds/modal/width/by/far",
            "https://example.com/very/long/tracking/url/that/exceeds/modal/width/by/far",
        )]);

        let mut buf = Buffer::empty(area);
        picker.render(area, &mut buf);

        let popup = centered_rect(76, 70, area);
        let row_y = popup.y + 1;
        let inner_right_x = popup.x + popup.width - 2; // last cell before right border '│'
        let mut row_text = String::new();
        for x in (popup.x + 1)..=inner_right_x {
            row_text.push_str(buf[(x, row_y)].symbol());
        }
        assert!(
            row_text.contains('…'),
            "expected ellipsis in truncated URL row: {row_text:?}"
        );
        assert_eq!(
            buf[(inner_right_x, row_y)].symbol(),
            " ",
            "expected 1-cell right margin before border"
        );
    }
}
