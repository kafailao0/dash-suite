//! Floating modal widgets: Help, Exit/Restart, Discard Changes, and Link Picker.

use std::collections::HashSet;
use std::process::{Command, Stdio};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};
use regex::Regex;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::terminal::{self, HyperlinkRegistry};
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

/// Split `text` into spans highlighting case-insensitive occurrences of `needle`.
pub fn highlight_search_spans(
    text: &str,
    needle: &str,
    base: Style,
    highlight: Style,
) -> Vec<Span<'static>> {
    if needle.is_empty() {
        return vec![Span::styled(text.to_string(), base)];
    }
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    if lower_needle.is_empty() || !lower_text.contains(&lower_needle) {
        return vec![Span::styled(text.to_string(), base)];
    }

    // Walk char indices safely even if lowercase changes byte lengths.
    let orig_chars: Vec<char> = text.chars().collect();
    let needle_chars: Vec<char> = lower_needle.chars().collect();
    let nlen = needle_chars.len();
    if nlen == 0 || orig_chars.len() < nlen {
        return vec![Span::styled(text.to_string(), base)];
    }

    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut i = 0usize;
    while i < orig_chars.len() {
        let mut matched = false;
        if i + nlen <= orig_chars.len() {
            matched = true;
            for k in 0..nlen {
                let lc = orig_chars[i + k].to_lowercase().next().unwrap_or('\0');
                if lc != needle_chars[k] {
                    matched = false;
                    break;
                }
            }
        }
        if matched {
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), base));
            }
            let seg: String = orig_chars[i..i + nlen].iter().collect();
            spans.push(Span::styled(seg, highlight));
            i += nlen;
        } else {
            buf.push(orig_chars[i]);
            i += 1;
        }
    }
    if !buf.is_empty() {
        spans.push(Span::styled(buf, base));
    }
    spans
}

// ---------------------------------------------------------------------------
// Searchable Help Modal (Box-Drawn Table + Inline Highlight + Emacs Search)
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

/// Searchable floating Help modal with box-drawn tables, inline match highlighting,
/// `n`/`N` match jumping, Emacs search editing, and Vim/page scrolling.
#[derive(Debug, Clone, Default)]
pub struct HelpModal {
    pub open: bool,
    pub sections: Vec<HelpSection>,
    pub filter: String,
    pub filtering: bool,
    /// Character cursor position inside `filter` for Emacs editing.
    pub filter_cursor: usize,
    pub scroll: usize,
    /// Active 0-based index into matching lines for `n`/`N` navigation.
    pub current_match: usize,
    last_view_height: usize,
}

impl HelpModal {
    pub fn new(sections: Vec<HelpSection>) -> Self {
        Self {
            open: false,
            sections,
            filter: String::new(),
            filtering: false,
            filter_cursor: 0,
            scroll: 0,
            current_match: 0,
            last_view_height: 20,
        }
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if !self.open {
            self.filtering = false;
            self.scroll = 0;
        }
    }

    fn sync_match_scroll(&mut self) {
        let matches = self.matching_line_indices();
        if matches.is_empty() {
            self.current_match = 0;
            return;
        }
        self.current_match = self.current_match.min(matches.len() - 1);
        let line_idx = matches[self.current_match];
        let vh = self.last_view_height.max(4);
        if line_idx < self.scroll || line_idx >= self.scroll + vh {
            self.scroll = line_idx.saturating_sub(vh / 3);
        }
    }

    fn jump_match(&mut self, forward: bool) {
        let matches = self.matching_line_indices();
        if matches.is_empty() {
            return;
        }
        if forward {
            self.current_match = (self.current_match + 1) % matches.len();
        } else {
            self.current_match = (self.current_match + matches.len() - 1) % matches.len();
        }
        self.sync_match_scroll();
    }

    /// Return 0-based line indices (matching `build_table_lines`) that contain `self.filter`.
    pub fn matching_line_indices(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut line_idx = 0usize;
        for (s_idx, section) in self.sections.iter().enumerate() {
            if s_idx > 0 {
                line_idx += 1; // spacer
            }
            if section.title.to_lowercase().contains(&needle) {
                out.push(line_idx);
            }
            line_idx += 1; // top box border with title
            for entry in &section.entries {
                if entry.key.to_lowercase().contains(&needle)
                    || entry.description.to_lowercase().contains(&needle)
                {
                    out.push(line_idx);
                }
                line_idx += 1;
            }
            line_idx += 1; // bottom box border
        }
        out
    }

    fn total_table_lines(&self) -> usize {
        let mut n = 0usize;
        for (s_idx, section) in self.sections.iter().enumerate() {
            if s_idx > 0 {
                n += 1;
            }
            n += 2 + section.entries.len();
        }
        n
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
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filter_cursor = 0;
                    self.filtering = false;
                    self.current_match = 0;
                    self.scroll = 0;
                }
                KeyCode::Enter => {
                    self.filtering = false;
                    self.current_match = 0;
                    self.sync_match_scroll();
                }
                KeyCode::Char('a') if ctrl => {
                    self.filter_cursor = 0;
                }
                KeyCode::Char('e') if ctrl => {
                    self.filter_cursor = self.filter.chars().count();
                }
                KeyCode::Char('u') if ctrl => {
                    let byte_idx = char_to_byte_idx(&self.filter, self.filter_cursor);
                    self.filter.drain(..byte_idx);
                    self.filter_cursor = 0;
                    self.current_match = 0;
                    self.sync_match_scroll();
                }
                KeyCode::Char('k') if ctrl => {
                    let byte_idx = char_to_byte_idx(&self.filter, self.filter_cursor);
                    self.filter.truncate(byte_idx);
                    self.current_match = 0;
                    self.sync_match_scroll();
                }
                KeyCode::Char('w') if ctrl => {
                    let chars: Vec<char> = self.filter.chars().collect();
                    let mut pos = self.filter_cursor.min(chars.len());
                    while pos > 0 && chars[pos - 1].is_whitespace() {
                        pos -= 1;
                    }
                    while pos > 0 && !chars[pos - 1].is_whitespace() {
                        pos -= 1;
                    }
                    let start_b = char_to_byte_idx(&self.filter, pos);
                    let end_b = char_to_byte_idx(&self.filter, self.filter_cursor);
                    self.filter.drain(start_b..end_b);
                    self.filter_cursor = pos;
                    self.current_match = 0;
                    self.sync_match_scroll();
                }
                KeyCode::Left => {
                    self.filter_cursor = self.filter_cursor.saturating_sub(1);
                }
                KeyCode::Right => {
                    let len = self.filter.chars().count();
                    self.filter_cursor = (self.filter_cursor + 1).min(len);
                }
                KeyCode::Home => {
                    self.filter_cursor = 0;
                }
                KeyCode::End => {
                    self.filter_cursor = self.filter.chars().count();
                }
                KeyCode::Backspace => {
                    if self.filter_cursor > 0 {
                        let end_b = char_to_byte_idx(&self.filter, self.filter_cursor);
                        let start_b = char_to_byte_idx(&self.filter, self.filter_cursor - 1);
                        self.filter.drain(start_b..end_b);
                        self.filter_cursor -= 1;
                        self.current_match = 0;
                        self.sync_match_scroll();
                    }
                }
                KeyCode::Delete => {
                    let len = self.filter.chars().count();
                    if self.filter_cursor < len {
                        let start_b = char_to_byte_idx(&self.filter, self.filter_cursor);
                        let end_b = char_to_byte_idx(&self.filter, self.filter_cursor + 1);
                        self.filter.drain(start_b..end_b);
                        self.current_match = 0;
                        self.sync_match_scroll();
                    }
                }
                KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    let byte_idx = char_to_byte_idx(&self.filter, self.filter_cursor);
                    self.filter.insert(byte_idx, c);
                    self.filter_cursor += 1;
                    self.current_match = 0;
                    self.sync_match_scroll();
                }
                _ => {}
            }
            return true;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let max_line = self.total_table_lines().saturating_sub(1);
        match key.code {
            KeyCode::Char('?') => {
                self.open = false;
                self.filtering = false;
            }
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.filter_cursor = 0;
                    self.current_match = 0;
                } else {
                    self.open = false;
                }
            }
            KeyCode::Char('/') => {
                self.filtering = true;
                self.filter_cursor = self.filter.chars().count();
            }
            KeyCode::Char('n') => self.jump_match(true),
            KeyCode::Char('N') => self.jump_match(false),
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1).min(max_line);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
            }
            KeyCode::Char('d') if ctrl || key.modifiers.is_empty() => {
                self.scroll = self.scroll.saturating_add(10).min(max_line);
            }
            KeyCode::Char('u') if ctrl || key.modifiers.is_empty() => {
                self.scroll = self.scroll.saturating_sub(10);
            }
            KeyCode::PageDown => {
                let step = self.last_view_height.max(10);
                self.scroll = self.scroll.saturating_add(step).min(max_line);
            }
            KeyCode::PageUp => {
                let step = self.last_view_height.max(10);
                self.scroll = self.scroll.saturating_sub(step);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.scroll = 0;
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.scroll = max_line;
            }
            _ => {}
        }
        true
    }

    /// Build aligned keybinding lines (used by tests & compact callers).
    #[cfg(test)]
    fn filtered_lines(&self) -> Vec<Line<'static>> {
        self.build_table_lines(78)
    }

    /// Build box-drawn table lines keeping ALL lines visible, with inline search highlighting.
    fn build_table_lines(&self, total_width: usize) -> Vec<Line<'static>> {
        let needle = self.filter.trim();
        let matches = self.matching_line_indices();
        let active_match_line = matches.get(self.current_match).copied();

        let raw_key_w = self
            .sections
            .iter()
            .flat_map(|s| s.entries.iter())
            .map(|e| e.key.width())
            .max()
            .unwrap_or(12)
            .max(12);
        let box_w = total_width.max(30);
        // Layout: `│ ` + key(key_col_w) + ` │ ` + desc(desc_col_w) + ` │`
        let key_col_w = raw_key_w.min(box_w.saturating_sub(18).max(10));
        let desc_col_w = box_w.saturating_sub(key_col_w + 7).max(10);

        let border_style = Style::default().fg(theme::MOCHA_SURFACE2);
        let hi_normal = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_YELLOW)
            .add_modifier(Modifier::BOLD);
        let hi_active = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_PEACH)
            .add_modifier(Modifier::BOLD);

        let mut lines = Vec::new();
        for (s_idx, section) in self.sections.iter().enumerate() {
            if s_idx > 0 {
                lines.push(Line::default());
            }

            let cur_line_idx = lines.len();
            let hi = if active_match_line == Some(cur_line_idx) {
                hi_active
            } else {
                hi_normal
            };

            // Top box border: `╭─ Title ───┬───╮`
            let title_text = format!(" {} ", section.title);
            let inner_top_w = key_col_w + desc_col_w + 5;
            let title_display = truncate_with_ellipsis(&title_text, inner_top_w.saturating_sub(2));
            let title_w = title_display.width();
            let rem_dashes = inner_top_w.saturating_sub(1 + title_w);
            let mut top_spans = vec![Span::styled("╭─", border_style)];
            top_spans.extend(highlight_search_spans(
                &title_display,
                needle,
                theme::heading_style(),
                hi,
            ));
            top_spans.push(Span::styled(
                format!("{}╮", "─".repeat(rem_dashes)),
                border_style,
            ));
            lines.push(Line::from(top_spans));

            for entry in &section.entries {
                let row_idx = lines.len();
                let row_hi = if active_match_line == Some(row_idx) {
                    hi_active
                } else {
                    hi_normal
                };

                let key_disp = truncate_with_ellipsis(&entry.key, key_col_w);
                let key_pad = key_col_w.saturating_sub(key_disp.width());
                let desc_disp = truncate_with_ellipsis(&entry.description, desc_col_w);
                let desc_pad = desc_col_w.saturating_sub(desc_disp.width());

                let mut row_spans = vec![Span::styled("│ ", border_style)];
                row_spans.extend(highlight_search_spans(
                    &key_disp,
                    needle,
                    theme::key_hint_style(),
                    row_hi,
                ));
                if key_pad > 0 {
                    row_spans.push(Span::raw(" ".repeat(key_pad)));
                }
                row_spans.push(Span::styled(" │ ", border_style));
                row_spans.extend(highlight_search_spans(
                    &desc_disp,
                    needle,
                    theme::text_style(),
                    row_hi,
                ));
                if desc_pad > 0 {
                    row_spans.push(Span::raw(" ".repeat(desc_pad)));
                }
                row_spans.push(Span::styled(" │", border_style));
                lines.push(Line::from(row_spans));
            }

            // Bottom border: `╰───┴───╯`
            let bot = format!(
                "╰{}┴{}╯",
                "─".repeat(key_col_w + 2),
                "─".repeat(desc_col_w + 2)
            );
            lines.push(Line::from(Span::styled(bot, border_style)));
        }

        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                "No keybindings configured.",
                theme::muted_style(),
            )));
        }
        lines
    }

    /// Render the floating help modal centered within `area`.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 20 || area.height < 6 {
            return;
        }
        let popup = centered_rect(76, 82, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(Span::styled(
                " Help ",
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        if inner.height < 3 || inner.width < 12 {
            return;
        }

        let content_h = usize::from(inner.height.saturating_sub(1));
        self.last_view_height = content_h;
        let content_rect = Rect::new(inner.x, inner.y, inner.width, content_h as u16);
        let bottom_rect = Rect::new(inner.x, inner.y + content_h as u16, inner.width, 1);

        let lines = self.build_table_lines(usize::from(inner.width));
        let total_lines = lines.len();
        let max_scroll = total_lines.saturating_sub(content_h);
        let scroll = self.scroll.min(max_scroll);
        self.scroll = scroll;

        let visible: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(content_h).collect();
        Paragraph::new(visible)
            .style(theme::modal_bg_style())
            .render(content_rect, buf);

        // Bottom bar: search bar (with Emacs cursor + match X/Y) + scroll indicator
        let matches = self.matching_line_indices();
        let match_badge = if !self.filter.trim().is_empty() {
            if matches.is_empty() {
                Span::styled(" (no matches)", theme::error_style())
            } else {
                let idx = self.current_match.min(matches.len() - 1) + 1;
                Span::styled(
                    format!(" (match {idx}/{})", matches.len()),
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                )
            }
        } else {
            Span::raw("")
        };

        let left_spans = if self.filtering {
            let byte_c = char_to_byte_idx(&self.filter, self.filter_cursor);
            let before = &self.filter[..byte_c];
            let after = &self.filter[byte_c..];
            vec![
                Span::styled(
                    " /",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(before.to_string(), theme::text_style()),
                Span::styled("▏", Style::default().fg(theme::MOCHA_BLUE)),
                Span::styled(after.to_string(), theme::text_style()),
                match_badge,
                Span::styled("  [↵: confirm, Esc: clear]", theme::muted_style()),
            ]
        } else if !self.filter.is_empty() {
            vec![
                Span::styled(
                    format!(" /{}", self.filter),
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                ),
                match_badge,
                Span::styled("  n/N jump · Esc clear", theme::muted_style()),
            ]
        } else {
            vec![Span::styled(
                " / search · j/k/u/d/PgUp/PgDn scroll · ?/Esc close",
                theme::muted_style(),
            )]
        };

        let end_line = (scroll + content_h).min(total_lines);
        let pct = (scroll * 100).checked_div(max_scroll).unwrap_or(100);
        let scroll_label = format!(" {}-{}/{} ({pct}%) ", scroll + 1, end_line, total_lines);

        let left_line = Line::from(left_spans);
        buf.set_line(bottom_rect.x, bottom_rect.y, &left_line, bottom_rect.width);

        let sw = scroll_label.width() as u16;
        if sw < bottom_rect.width
            && usize::from(sw) + left_line.width() < usize::from(bottom_rect.width)
        {
            let sx = bottom_rect.x + bottom_rect.width.saturating_sub(sw);
            buf.set_line(
                sx,
                bottom_rect.y,
                &Line::from(Span::styled(scroll_label, theme::dim_style())),
                sw,
            );
        }
    }
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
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
    /// Restart by exiting with [`EXIT_CODE_RESTART`] (75) or in-place `exec`.
    Restart,
}

/// Floating Exit / Restart confirmation modal.
#[derive(Debug, Clone, Default)]
pub struct ExitModal {
    pub open: bool,
    /// 0 = Quit, 1 = Restart, 2 = Cancel
    pub selected: usize,
    /// Optional custom title (defaults to `" Exit "`).
    pub title: Option<String>,
    /// Optional application name rendered in the prompt (`Quit or restart <app_name>?`).
    pub app_name: Option<String>,
}

impl ExitModal {
    /// Construct an Exit modal tailored to `app_name` (`" Exit <app_name> "` / `"Quit or restart <app_name>?"`).
    pub fn for_app(app_name: impl Into<String>) -> Self {
        let name = app_name.into();
        Self {
            open: false,
            selected: 0,
            title: Some(format!(" Exit {name} ")),
            app_name: Some(name),
        }
    }

    pub fn with_title(title: impl Into<String>) -> Self {
        let title_str = title.into();
        let app_name = title_str
            .trim()
            .strip_prefix("Exit ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Self {
            open: false,
            selected: 0,
            title: Some(title_str),
            app_name,
        }
    }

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
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            self.open = false;
            return ExitAction::Quit;
        }
        if ctrl || alt {
            return ExitAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => {
                self.open = false;
                ExitAction::Cancel
            }
            KeyCode::Char('y') => {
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
        let popup = centered_fixed_rect(54, 7, area);
        Clear.render(popup, buf);

        let title = self.title.as_deref().unwrap_or(" Exit ");
        let block = Block::default()
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let btn = |label: &str, idx: usize, accent: Color| -> Span<'static> {
            let style = if self.selected == idx {
                Style::default()
                    .bg(theme::MOCHA_BLUE)
                    .fg(theme::MOCHA_CRUST)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(accent)
            };
            Span::styled(format!(" {label} "), style)
        };

        let prompt = match self.app_name.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(name) => format!("Quit or restart {name}?"),
            None => "Quit or restart the application?".to_string(),
        };

        let lines = vec![
            Line::from(Span::styled(prompt, theme::text_style())),
            Line::default(),
            Line::from(vec![
                btn("[y/↵] Quit", 0, theme::MOCHA_GREEN),
                Span::styled(" · ", theme::dim_style()),
                btn("[r] Restart", 1, theme::MOCHA_PEACH),
                Span::styled(" · ", theme::dim_style()),
                btn("[n/Esc] Cancel", 2, theme::MOCHA_RED),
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
    /// 0 = Discard (default), 1 = Keep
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
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return DiscardAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => {
                self.open = false;
                DiscardAction::Cancel
            }
            KeyCode::Char('y') => {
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
                if self.selected == 0 {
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
        let popup = centered_fixed_rect(52, 7, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(Span::styled(
                " Discard Changes ",
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::warning_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let btn = |label: &str, idx: usize, danger: bool| -> Span<'static> {
            let style = if self.selected == idx {
                let bg = if danger {
                    theme::MOCHA_RED
                } else {
                    theme::MOCHA_BLUE
                };
                Style::default()
                    .bg(bg)
                    .fg(theme::MOCHA_CRUST)
                    .add_modifier(Modifier::BOLD)
            } else {
                let fg = if danger {
                    theme::MOCHA_RED
                } else {
                    theme::MOCHA_GREEN
                };
                Style::default().fg(fg)
            };
            Span::styled(format!(" {label} "), style)
        };

        let lines = vec![
            Line::from(Span::styled(self.message.clone(), theme::text_style())),
            Line::default(),
            Line::from(vec![
                btn("[y/↵] Discard", 0, true),
                Span::styled(" · ", theme::dim_style()),
                btn("[n/Esc] Keep", 1, false),
            ]),
        ];

        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Generic Link Picker Modal (Vimium Hints + Live Search + Copy/Browser Modes)
// ---------------------------------------------------------------------------

/// Vimium hint alphabet excluding navigation/mode keys (`j`, `k`, `g`, `y`, `w`, `/`, `?`).
const VIMIUM_HINT_CHARS: &[char] = &[
    'a', 's', 'd', 'f', 'e', 'r', 't', 'c', 'v', 'b', 'n', 'm', 'i', 'o', 'p', 'u', 'z', 'x', 'q',
];

/// Generate `count` prefix-free Vimium hint labels scaling smoothly past 9 and 19 links.
pub fn generate_vimium_hints(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let b = VIMIUM_HINT_CHARS.len();
    if count <= b {
        return VIMIUM_HINT_CHARS[..count]
            .iter()
            .map(|c| c.to_string())
            .collect();
    }
    let mut out = Vec::with_capacity(count);
    if count <= b * b {
        let singles = (b * b - count) / (b - 1);
        for &c in &VIMIUM_HINT_CHARS[..singles] {
            out.push(c.to_string());
        }
        'outer: for &p in &VIMIUM_HINT_CHARS[singles..] {
            for &s in VIMIUM_HINT_CHARS {
                out.push(format!("{p}{s}"));
                if out.len() == count {
                    break 'outer;
                }
            }
        }
        return out;
    }
    // 3-char fallback for huge link lists
    'l1: for &c1 in VIMIUM_HINT_CHARS {
        for &c2 in VIMIUM_HINT_CHARS {
            for &c3 in VIMIUM_HINT_CHARS {
                out.push(format!("{c1}{c2}{c3}"));
                if out.len() == count {
                    break 'l1;
                }
            }
        }
    }
    out
}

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

    pub fn badge(&self) -> (&'static str, Color) {
        let lower = self.url.to_ascii_lowercase();
        if lower.contains("docs.google.com/document/") {
            ("DOC", theme::MOCHA_BLUE)
        } else if lower.contains("docs.google.com/spreadsheets/") {
            ("SHT", theme::MOCHA_GREEN)
        } else {
            ("WEB", theme::MOCHA_OVERLAY2)
        }
    }
}

/// Action returned by [`LinkPickerModal::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkPickerAction {
    None,
    Close,
    Open(String),
    OpenInBrowser(String),
    OpenNewTab(String),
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

/// Generic floating Link Picker modal with prefix-free Vimium hints, `/` live search,
/// `y` copy mode, `w` force-browser mode, `Shift+hint`/`Shift+Enter` new tab, type badges,
/// and OSC 8 clickable links.
#[derive(Debug, Clone, Default)]
pub struct LinkPickerModal {
    pub open: bool,
    pub links: Vec<LinkItem>,
    pub selected: usize,
    pub scroll: usize,
    pub search: String,
    pub searching: bool,
    pub copy_mode: bool,
    pub browser_mode: bool,
    pub hint_prefix: String,
    pub hint_new_tab: bool,
}

impl LinkPickerModal {
    /// Extract and deduplicate `https?://` URLs from `text` merged with `osc8_links`.
    pub fn extract_links(text: &str, osc8_links: &[LinkItem]) -> Vec<LinkItem> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<LinkItem> = Vec::new();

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
        self.search.clear();
        self.searching = false;
        self.copy_mode = false;
        self.browser_mode = false;
        self.hint_prefix.clear();
        self.hint_new_tab = false;
        self.open = true;
    }

    /// Open the modal by extracting links from plain text and OSC 8 link metadata.
    pub fn open_from_sources(&mut self, text: &str, osc8_links: &[LinkItem]) {
        let links = Self::extract_links(text, osc8_links);
        self.open_with_links(links);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.searching = false;
        self.hint_prefix.clear();
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        let q = self.search.trim().to_lowercase();
        if q.is_empty() {
            return (0..self.links.len()).collect();
        }
        self.links
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.label.to_lowercase().contains(&q) || item.url.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn dispatch_url(&mut self, url: String, new_tab: bool) -> LinkPickerAction {
        self.open = false;
        self.hint_prefix.clear();
        if self.copy_mode {
            let _ = terminal::copy_to_clipboard(&url);
            LinkPickerAction::Copy(url)
        } else if new_tab {
            LinkPickerAction::OpenNewTab(url)
        } else if self.browser_mode {
            LinkPickerAction::OpenInBrowser(url)
        } else {
            LinkPickerAction::Open(url)
        }
    }

    /// Handle a key event.
    pub fn handle_key(&mut self, key: KeyEvent) -> LinkPickerAction {
        if !self.open {
            return LinkPickerAction::None;
        }

        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.search.clear();
                    self.searching = false;
                    self.selected = 0;
                    self.scroll = 0;
                }
                KeyCode::Enter => {
                    self.searching = false;
                }
                KeyCode::Backspace => {
                    self.search.pop();
                    self.selected = 0;
                    self.scroll = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.search.push(c);
                    self.selected = 0;
                    self.scroll = 0;
                }
                _ => {}
            }
            return LinkPickerAction::None;
        }

        let visible = self.visible_indices();
        let count = visible.len();
        if count > 0 {
            self.selected = self.selected.min(count - 1);
        } else {
            self.selected = 0;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // If typing a multi-char Vimium hint prefix, complete or cancel it first.
        if !self.hint_prefix.is_empty() {
            if key.code == KeyCode::Esc {
                self.hint_prefix.clear();
                self.hint_new_tab = false;
                return LinkPickerAction::None;
            }
            if let KeyCode::Char(ch) = key.code {
                let lc = ch.to_ascii_lowercase();
                if VIMIUM_HINT_CHARS.contains(&lc) {
                    let candidate = format!("{}{lc}", self.hint_prefix);
                    let hints = generate_vimium_hints(count);
                    if let Some(pos) = hints.iter().position(|h| h == &candidate) {
                        let url = self.links[visible[pos]].url.clone();
                        let nt = self.hint_new_tab || ch.is_ascii_uppercase() || shift;
                        self.hint_prefix.clear();
                        self.hint_new_tab = false;
                        return self.dispatch_url(url, nt);
                    }
                    if hints.iter().any(|h| h.starts_with(&candidate)) {
                        self.hint_prefix = candidate;
                        return LinkPickerAction::None;
                    }
                }
                self.hint_prefix.clear();
                self.hint_new_tab = false;
                return LinkPickerAction::None;
            }
        }

        match key.code {
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.selected = 0;
                    self.scroll = 0;
                    LinkPickerAction::None
                } else if self.copy_mode || self.browser_mode {
                    self.copy_mode = false;
                    self.browser_mode = false;
                    LinkPickerAction::None
                } else {
                    self.open = false;
                    LinkPickerAction::Close
                }
            }
            KeyCode::Char('/') => {
                self.searching = true;
                LinkPickerAction::None
            }
            KeyCode::Char('y') if !ctrl => {
                if self.copy_mode {
                    if let Some(&idx) = visible.get(self.selected) {
                        let url = self.links[idx].url.clone();
                        return self.dispatch_url(url, false);
                    }
                }
                self.copy_mode = !self.copy_mode;
                if self.copy_mode {
                    self.browser_mode = false;
                }
                LinkPickerAction::None
            }
            KeyCode::Char('w') if !ctrl => {
                self.browser_mode = !self.browser_mode;
                if self.browser_mode {
                    self.copy_mode = false;
                }
                LinkPickerAction::None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if count > 0 && self.selected + 1 < count {
                    self.selected += 1;
                }
                LinkPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                LinkPickerAction::None
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.selected = 0;
                LinkPickerAction::None
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.selected = count.saturating_sub(1);
                LinkPickerAction::None
            }
            KeyCode::Char('d') if ctrl => {
                self.selected = (self.selected + 10).min(count.saturating_sub(1));
                LinkPickerAction::None
            }
            KeyCode::Char('u') if ctrl => {
                self.selected = self.selected.saturating_sub(10);
                LinkPickerAction::None
            }
            KeyCode::PageDown => {
                self.selected = (self.selected + 12).min(count.saturating_sub(1));
                LinkPickerAction::None
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(12);
                LinkPickerAction::None
            }
            KeyCode::Enter => {
                if let Some(&idx) = visible.get(self.selected) {
                    let url = self.links[idx].url.clone();
                    self.dispatch_url(url, shift)
                } else {
                    LinkPickerAction::None
                }
            }
            KeyCode::Char(c @ '1'..='9') => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(&real_idx) = visible.get(idx) {
                    let url = self.links[real_idx].url.clone();
                    self.dispatch_url(url, shift)
                } else {
                    LinkPickerAction::None
                }
            }
            KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                let lc = ch.to_ascii_lowercase();
                if VIMIUM_HINT_CHARS.contains(&lc) {
                    let is_new_tab = ch.is_ascii_uppercase() || shift;
                    let candidate = lc.to_string();
                    let hints = generate_vimium_hints(count);
                    if let Some(pos) = hints.iter().position(|h| h == &candidate) {
                        let url = self.links[visible[pos]].url.clone();
                        return self.dispatch_url(url, is_new_tab);
                    }
                    if hints.iter().any(|h| h.starts_with(&candidate)) {
                        self.hint_prefix = candidate;
                        self.hint_new_tab = is_new_tab;
                        return LinkPickerAction::None;
                    }
                }
                LinkPickerAction::None
            }
            _ => LinkPickerAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.render_with_hyperlinks(area, buf, None);
    }

    pub fn render_with_hyperlinks(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        mut hyperlinks: Option<&mut HyperlinkRegistry>,
    ) {
        if !self.open || area.width < 24 || area.height < 6 {
            return;
        }
        let popup = centered_rect(80, 74, area);
        Clear.render(popup, buf);

        let mode_suffix = if self.copy_mode {
            " [COPY MODE] "
        } else if self.browser_mode {
            " [BROWSER MODE] "
        } else if !self.hint_prefix.is_empty() {
            " [HINT...] "
        } else {
            ""
        };
        let border_style = if self.copy_mode {
            Style::default().fg(theme::MOCHA_GREEN)
        } else if self.browser_mode {
            Style::default().fg(theme::MOCHA_PEACH)
        } else {
            theme::focused_border_style()
        };
        let title_color = if self.copy_mode {
            theme::MOCHA_GREEN
        } else if self.browser_mode {
            theme::MOCHA_PEACH
        } else {
            theme::MOCHA_BLUE
        };

        let block = Block::default()
            .title(Span::styled(
                format!(" Links{mode_suffix} "),
                Style::default()
                    .fg(title_color)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(border_style)
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        if inner.height < 2 || inner.width < 16 {
            return;
        }

        let visible = self.visible_indices();
        let list_h = usize::from(inner.height.saturating_sub(1));
        let list_rect = Rect::new(inner.x, inner.y, inner.width, list_h as u16);
        let footer_rect = Rect::new(inner.x, inner.y + list_h as u16, inner.width, 1);

        if visible.is_empty() {
            let empty_msg = if self.search.is_empty() {
                "No links found."
            } else {
                "No links match the current search."
            };
            Paragraph::new(empty_msg)
                .style(theme::muted_style())
                .render(list_rect, buf);
        } else {
            self.selected = self.selected.min(visible.len() - 1);
            if self.selected < self.scroll {
                self.scroll = self.selected;
            } else if self.selected >= self.scroll + list_h {
                self.scroll = self.selected + 1 - list_h;
            }

            let hints = generate_vimium_hints(visible.len());
            let hint_col_w = hints.iter().map(|h| h.len()).max().unwrap_or(1) + 2;
            let max_row_w = usize::from(inner.width).saturating_sub(1);
            let needle = self.search.trim();
            let hi_style = Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD);

            let lines: Vec<Line<'static>> = visible
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(list_h)
                .map(|(vis_idx, &real_idx)| {
                    let item = &self.links[real_idx];
                    let is_sel = vis_idx == self.selected;
                    let row_bg = if is_sel {
                        theme::MOCHA_SURFACE0
                    } else {
                        Color::Reset
                    };
                    let row_style = Style::default().fg(theme::MOCHA_TEXT).bg(row_bg);

                    let hint = &hints[vis_idx];
                    let hint_matches_prefix =
                        !self.hint_prefix.is_empty() && hint.starts_with(&self.hint_prefix);
                    let hint_style = if hint_matches_prefix {
                        Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(theme::MOCHA_PEACH)
                            .add_modifier(Modifier::BOLD)
                    } else if self.copy_mode {
                        Style::default()
                            .fg(theme::MOCHA_GREEN)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                            .fg(theme::MOCHA_PEACH)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD)
                    };
                    let hint_text = format!("[{hint}]");
                    let hint_pad = hint_col_w.saturating_sub(hint_text.width());

                    let (badge_lbl, badge_color) = item.badge();
                    let badge_text = format!(" {badge_lbl} ");

                    let mut spans = vec![
                        Span::styled(hint_text, hint_style),
                        Span::styled(" ".repeat(hint_pad + 1), Style::default().bg(row_bg)),
                        Span::styled(
                            badge_text.clone(),
                            Style::default()
                                .fg(badge_color)
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];

                    let prefix_w = hint_col_w + 1 + badge_text.width();
                    let remaining = max_row_w.saturating_sub(prefix_w);

                    let link_base = if let Some(ref mut reg) = hyperlinks {
                        let tag = reg.register(item.url.clone());
                        theme::link_style().bg(row_bg).underline_color(tag)
                    } else {
                        theme::link_style().bg(row_bg)
                    };

                    if item.label != item.url {
                        let sep = " — ";
                        let sep_w = sep.width();
                        if item.label.width() + sep_w + item.url.width() <= remaining {
                            spans.extend(highlight_search_spans(
                                &item.label,
                                needle,
                                row_style,
                                hi_style,
                            ));
                            spans.push(Span::styled(sep, theme::muted_style().bg(row_bg)));
                            spans.extend(highlight_search_spans(
                                &item.url, needle, link_base, hi_style,
                            ));
                        } else if remaining > sep_w + 4 {
                            let max_label = (remaining / 2)
                                .max(8)
                                .min(remaining.saturating_sub(sep_w + 4));
                            let label_display = truncate_with_ellipsis(&item.label, max_label);
                            let url_budget =
                                remaining.saturating_sub(label_display.width() + sep_w);
                            let url_display = truncate_with_ellipsis(&item.url, url_budget);
                            spans.extend(highlight_search_spans(
                                &label_display,
                                needle,
                                row_style,
                                hi_style,
                            ));
                            spans.push(Span::styled(sep, theme::muted_style().bg(row_bg)));
                            spans.extend(highlight_search_spans(
                                &url_display,
                                needle,
                                link_base,
                                hi_style,
                            ));
                        } else {
                            let label_display = truncate_with_ellipsis(&item.label, remaining);
                            spans.extend(highlight_search_spans(
                                &label_display,
                                needle,
                                row_style,
                                hi_style,
                            ));
                        }
                    } else {
                        let url_display = truncate_with_ellipsis(&item.url, remaining);
                        spans.extend(highlight_search_spans(
                            &url_display,
                            needle,
                            link_base,
                            hi_style,
                        ));
                    }

                    Line::from(spans).style(row_style)
                })
                .collect();

            Paragraph::new(lines)
                .style(theme::modal_bg_style())
                .render(list_rect, buf);
        }

        // Bottom hint / search bar
        let footer_line = if self.searching {
            Line::from(vec![
                Span::styled(
                    " /",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(self.search.clone(), theme::text_style()),
                Span::styled("▏", Style::default().fg(theme::MOCHA_BLUE)),
                Span::styled(
                    format!("  ({}/{})", visible.len(), self.links.len()),
                    theme::muted_style(),
                ),
            ])
        } else if !self.search.is_empty() {
            Line::from(vec![
                Span::styled(
                    format!(" /{}", self.search),
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        " ({}/{}) · hint/↵ open · S-hint tab · y copy · w browser · Esc clear",
                        visible.len(),
                        self.links.len()
                    ),
                    theme::muted_style(),
                ),
            ])
        } else {
            Line::from(Span::styled(
                " hint/↵ open · S-hint tab · / search · y copy · w browser · Esc close",
                theme::muted_style(),
            ))
        };
        buf.set_line(
            footer_rect.x,
            footer_rect.y,
            &footer_line,
            footer_rect.width,
        );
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
pub fn open_url(url: &str, open_command: Option<&str>) -> OpenUrlStatus {
    let explicit_cmd = open_command.map(str::trim).filter(|s| !s.is_empty());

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
    fn vimium_hints_are_prefix_free_beyond_single_chars() {
        let hints = generate_vimium_hints(30);
        assert_eq!(hints.len(), 30);
        for (i, a) in hints.iter().enumerate() {
            for (j, b) in hints.iter().enumerate() {
                if i != j {
                    assert!(
                        !b.starts_with(a),
                        "hint {a:?} must not be a prefix of {b:?}"
                    );
                }
            }
        }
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
    fn link_picker_quick_open_hints_modes_and_search() {
        let mut picker = LinkPickerModal::default();
        picker.open_with_links(vec![
            LinkItem::new("Spec Doc", "https://docs.google.com/document/d/abc/edit"),
            LinkItem::new(
                "Cost Sheet",
                "https://docs.google.com/spreadsheets/d/xyz/edit",
            ),
        ]);

        // Numeric quick-open still works
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('2'))),
            LinkPickerAction::Open("https://docs.google.com/spreadsheets/d/xyz/edit".to_string())
        );
        assert!(!picker.open);

        // Vimium hint + Shift+hint -> OpenNewTab
        picker.open_with_links(vec![
            LinkItem::new("Spec Doc", "https://docs.google.com/document/d/abc/edit"),
            LinkItem::new(
                "Cost Sheet",
                "https://docs.google.com/spreadsheets/d/xyz/edit",
            ),
        ]);
        assert_eq!(
            picker.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT)),
            LinkPickerAction::OpenNewTab(
                "https://docs.google.com/spreadsheets/d/xyz/edit".to_string()
            )
        );

        // Browser mode (`w`) + hint -> OpenInBrowser
        picker.open_with_links(vec![LinkItem::new(
            "Spec Doc",
            "https://docs.google.com/document/d/abc/edit",
        )]);
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('w'))),
            LinkPickerAction::None
        );
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('a'))),
            LinkPickerAction::OpenInBrowser(
                "https://docs.google.com/document/d/abc/edit".to_string()
            )
        );
    }

    #[test]
    fn exit_modal_parity_keys_and_app_name() {
        let mut modal = ExitModal::for_app("gdocs-dash");
        assert_eq!(modal.title.as_deref(), Some(" Exit gdocs-dash "));
        assert_eq!(modal.app_name.as_deref(), Some("gdocs-dash"));

        // y, Enter (default 0), and Ctrl-c all confirm Quit
        modal.open();
        assert_eq!(modal.handle_key(key(KeyCode::Char('y'))), ExitAction::Quit);
        assert!(!modal.open);

        modal.open();
        assert_eq!(modal.handle_key(key(KeyCode::Enter)), ExitAction::Quit);
        assert!(!modal.open);

        modal.open();
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            ExitAction::Quit
        );
        assert!(!modal.open);

        // q, c, Ctrl-r, Alt-y must NOT trigger actions
        modal.open();
        assert_eq!(modal.handle_key(key(KeyCode::Char('q'))), ExitAction::None);
        assert!(modal.open);
        assert_eq!(modal.handle_key(key(KeyCode::Char('c'))), ExitAction::None);
        assert!(modal.open);
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            ExitAction::None
        );
        assert!(modal.open);
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT)),
            ExitAction::None
        );
        assert!(modal.open);

        // r -> Restart
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('r'))),
            ExitAction::Restart
        );
        assert_eq!(EXIT_CODE_RESTART, 75);

        // n and Esc -> Cancel
        modal.open();
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('n'))),
            ExitAction::Cancel
        );
        modal.open();
        assert_eq!(modal.handle_key(key(KeyCode::Esc)), ExitAction::Cancel);
    }

    #[test]
    fn discard_modal_parity_keys() {
        let mut modal = DiscardModal::default();

        // Default selection 0 = Discard -> Enter confirms Discard
        modal.open_with_message("Discard unsaved draft?");
        assert_eq!(modal.selected, 0);
        assert_eq!(
            modal.handle_key(key(KeyCode::Enter)),
            DiscardAction::Discard
        );
        assert!(!modal.open);

        // y -> Discard; d, c, Ctrl-y, Alt-n -> None
        modal.open_with_message("Discard?");
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('d'))),
            DiscardAction::None
        );
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('c'))),
            DiscardAction::None
        );
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            DiscardAction::None
        );
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::ALT)),
            DiscardAction::None
        );
        assert!(modal.open);
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('y'))),
            DiscardAction::Discard
        );

        // Toggle to 1 = Keep -> Enter cancels; n / Esc cancel
        modal.open_with_message("Discard?");
        assert_eq!(modal.handle_key(key(KeyCode::Right)), DiscardAction::None);
        assert_eq!(modal.selected, 1);
        assert_eq!(modal.handle_key(key(KeyCode::Enter)), DiscardAction::Cancel);

        modal.open_with_message("Discard?");
        assert_eq!(
            modal.handle_key(key(KeyCode::Char('n'))),
            DiscardAction::Cancel
        );
        modal.open_with_message("Discard?");
        assert_eq!(modal.handle_key(key(KeyCode::Esc)), DiscardAction::Cancel);
    }

    #[test]
    fn help_modal_filter_emacs_edit_and_escape_flow() {
        let mut modal = HelpModal::new(vec![HelpSection::new(
            "Navigation",
            vec![
                HelpEntry::new("j/k", "Move cursor"),
                HelpEntry::new("c", "Compose message"),
            ],
        )]);
        assert!(modal.handle_key(key(KeyCode::Char('?'))));
        assert!(modal.open);

        // Bare `q` must NOT close HelpModal
        modal.handle_key(key(KeyCode::Char('q')));
        assert!(modal.open);

        modal.handle_key(key(KeyCode::Char('/')));
        modal.handle_key(key(KeyCode::Char('c')));
        modal.handle_key(key(KeyCode::Enter));
        assert_eq!(modal.filter, "c");
        assert!(!modal.filtering);
        assert!(!modal.matching_line_indices().is_empty());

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
        let area = Rect::new(0, 0, 70, 22);

        // HelpModal
        let mut help = HelpModal::new(vec![HelpSection::new(
            "Nav",
            vec![HelpEntry::new("j/k", "Move")],
        )]);
        help.open = true;
        let mut buf = Buffer::empty(area);
        help.render(area, &mut buf);
        let popup = centered_rect(76, 82, area);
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
        let popup = centered_fixed_rect(54, 7, area);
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
        let popup = centered_fixed_rect(52, 7, area);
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
        let popup = centered_rect(80, 74, area);
        assert_eq!(buf[(popup.x, popup.y)].bg, ratatui::style::Color::Reset);
        // Unselected second row should have transparent Reset background
        assert_eq!(
            buf[(popup.x + 1, popup.y + 2)].bg,
            ratatui::style::Color::Reset
        );
    }

    #[test]
    fn help_modal_box_table_aligns_columns() {
        let modal = HelpModal::new(vec![HelpSection::new(
            "Navigation",
            vec![
                HelpEntry::new("1-8 / Tab / h,l", "Switch inbox tabs"),
                HelpEntry::new("x / C-x / X", "Toggle select / select all"),
                HelpEntry::new("j/k", "Move"),
            ],
        )]);

        let lines = modal.filtered_lines();
        // Line 0 is top box border; lines 1..=3 are table rows; line 4 is bottom border
        let pipe_cols: Vec<usize> = lines[1..=3]
            .iter()
            .map(|l| {
                let s: String = l.spans.iter().map(|sp| sp.content.as_ref()).collect();
                s.find(" │ ").expect("row should have column separator")
            })
            .collect();
        assert_eq!(pipe_cols[0], pipe_cols[1]);
        assert_eq!(pipe_cols[1], pipe_cols[2]);
    }

    #[test]
    fn link_picker_truncates_long_urls_with_ellipsis_and_right_margin() {
        let area = Rect::new(0, 0, 56, 12);
        let mut picker = LinkPickerModal::default();
        picker.open_with_links(vec![LinkItem::new(
            "https://example.com/very/long/tracking/url/that/exceeds/modal/width/by/far",
            "https://example.com/very/long/tracking/url/that/exceeds/modal/width/by/far",
        )]);

        let mut buf = Buffer::empty(area);
        picker.render(area, &mut buf);

        let popup = centered_rect(80, 74, area);
        let row_y = popup.y + 1;
        let inner_right_x = popup.x + popup.width - 2;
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
