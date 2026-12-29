//! UI rendering, modals, and shared formatting helpers for `gmail-dash`.

pub mod composer;
pub mod inbox;
pub mod login;
pub mod thread;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, TimeZone};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::footer::SPINNER_FRAMES;
use dash_ui::modals::{centered_fixed_rect, centered_rect, HelpEntry, HelpSection};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::gmail::{FilterPreset, Label, Thread, GMAIL_CATEGORY_LABELS};
use crate::people::{parse_email_addresses, Contact, ContactDirectory};

/// Date grouping bucket for Inbox list dividers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateGroup {
    Today,
    Yesterday,
    ThisWeek,
    Older,
}

impl DateGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::ThisWeek => "This Week",
            Self::Older => "Older",
        }
    }
}

/// Convert epoch milliseconds to a local `DateTime<Local>`.
pub fn ms_to_local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

/// Classify a thread timestamp into Today / Yesterday / This Week / Older.
pub fn date_group_for_ms(ms: i64, now: DateTime<Local>) -> DateGroup {
    let Some(dt) = ms_to_local(ms) else {
        return DateGroup::Older;
    };
    let today = now.date_naive();
    let d = dt.date_naive();
    if d == today {
        DateGroup::Today
    } else if today.pred_opt() == Some(d) {
        DateGroup::Yesterday
    } else if (today - d).num_days() <= 7 && d <= today {
        DateGroup::ThisWeek
    } else {
        DateGroup::Older
    }
}

/// Format a smart local 12h AM/PM timestamp (`%-I:%M %p` today, `%b %-d` this year, `%Y-%m-%d` prior years).
pub fn format_smart_timestamp(ms: i64, now: DateTime<Local>) -> String {
    let Some(dt) = ms_to_local(ms) else {
        return String::new();
    };
    let today = now.date_naive();
    let d = dt.date_naive();
    if d == today {
        dt.format("%-I:%M %p").to_string()
    } else if dt.year() == now.year() {
        dt.format("%b %-d").to_string()
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

/// Format a full 12h AM/PM timestamp for Thread Detail message headers.
pub fn format_full_timestamp(ms: i64, now: DateTime<Local>) -> String {
    let Some(dt) = ms_to_local(ms) else {
        return String::new();
    };
    let today = now.date_naive();
    let d = dt.date_naive();
    if d == today {
        format!("Today, {}", dt.format("%-I:%M %p"))
    } else if dt.year() == now.year() {
        dt.format("%b %-d, %-I:%M %p").to_string()
    } else {
        dt.format("%b %-d, %Y, %-I:%M %p").to_string()
    }
}

/// Format relative time since the last background sync for footer `right_text`.
pub fn format_relative_sync(last_sync: Option<Instant>) -> Option<String> {
    let elapsed = last_sync?.elapsed().as_secs();
    if elapsed < 60 {
        Some("synced just now ".to_string())
    } else if elapsed < 3600 {
        Some(format!("synced {}m ago ", elapsed / 60))
    } else {
        Some(format!("synced {}h ago ", elapsed / 3600))
    }
}

/// Build a Nerd Font powerline pill (`{text}`) with transparent outer caps.
pub fn powerline_pill(text: impl Into<String>, fg: Color, bg: Color) -> Vec<Span<'static>> {
    vec![
        Span::styled("", Style::default().fg(bg).bg(Color::Reset)),
        Span::styled(
            text.into(),
            Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled("", Style::default().fg(bg).bg(Color::Reset)),
    ]
}

/// Return up to `max_labels` user-defined Gmail label names for a thread.
pub fn user_label_names(thread: &Thread, labels: &[Label], max_labels: usize) -> Vec<String> {
    let mut out = Vec::new();
    for lid in thread.all_label_ids() {
        if let Some(l) = labels.iter().find(|l| l.id == lid) {
            if l.label_type.as_deref() == Some("user") && !out.contains(&l.name) {
                out.push(l.name.clone());
                if out.len() >= max_labels {
                    break;
                }
            }
        }
    }
    out
}

/// Format a short participant summary for a thread (e.g. "Alice, Bob").
pub fn format_participants(thread: &Thread) -> String {
    let mut names: Vec<String> = Vec::new();
    for msg in &thread.messages {
        let from = msg.from();
        if from.trim().is_empty() {
            continue;
        }
        let parsed = parse_email_addresses(from);
        let display = if let Some((name, email)) = parsed.into_iter().next() {
            match name {
                Some(n) if !n.trim().is_empty() => {
                    // Use first name or concise display name
                    n.trim().to_string()
                }
                _ => email.split('@').next().unwrap_or(&email).to_string(),
            }
        } else {
            from.trim().to_string()
        };
        if !display.is_empty() && !names.iter().any(|existing| existing == &display) {
            names.push(display);
        }
    }
    if names.is_empty() {
        "(unknown)".to_string()
    } else {
        names.join(", ")
    }
}

/// Truncate or pad a string to an exact terminal column width.
pub fn fit_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let w = s.width();
    if w <= max_width {
        return format!("{s}{}", " ".repeat(max_width - w));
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
    if used + 1 < max_width {
        out.push_str(&" ".repeat(max_width - used - 1));
    }
    out
}

/// Truncate a string to at most `max_width` columns without trailing padding.
pub fn truncate_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if s.width() <= max_width {
        return s.to_string();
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

/// Friendly human-readable label name for Gmail system/category/user labels.
pub fn friendly_label_name(label_id: &str, labels: &[Label]) -> Option<String> {
    if let Some(l) = labels.iter().find(|l| l.id == label_id) {
        if l.label_type.as_deref() == Some("user") {
            return Some(l.name.clone());
        }
    }
    match label_id {
        "CATEGORY_PERSONAL" => Some("Primary".to_string()),
        "CATEGORY_UPDATES" => Some("Updates".to_string()),
        "CATEGORY_FORUMS" => Some("Forums".to_string()),
        "CATEGORY_SOCIAL" => Some("Social".to_string()),
        "CATEGORY_PROMOTIONS" => Some("Promotions".to_string()),
        "STARRED" => Some("Starred".to_string()),
        "DRAFT" => Some("Draft".to_string()),
        "IMPORTANT" => Some("Important".to_string()),
        "INBOX" | "UNREAD" | "SENT" | "TRASH" | "SPAM" => None,
        other => labels
            .iter()
            .find(|l| l.id == other)
            .map(|l| l.name.clone()),
    }
}

/// Format byte sizes in human-readable form.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

// ---------------------------------------------------------------------------
// Label / Category Picker Modal (`c`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LabelChoice {
    pub id: String,
    pub name: String,
    pub is_category: bool,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub enum LabelPickerAction {
    None,
    Close,
    Apply {
        thread_ids: Vec<String>,
        add: Vec<String>,
        remove: Vec<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct LabelPickerModal {
    pub open: bool,
    pub thread_ids: Vec<String>,
    pub choices: Vec<LabelChoice>,
    pub initial_active: Vec<bool>,
    pub selected: usize,
    pub scroll: usize,
    pub filter: String,
    pub filtering: bool,
}

impl LabelPickerModal {
    pub fn open_for_threads(
        &mut self,
        thread_ids: Vec<String>,
        current_labels: &[String],
        all_labels: &[Label],
    ) {
        let mut choices = Vec::new();
        let categories = [
            ("CATEGORY_PERSONAL", "Category: Primary"),
            ("CATEGORY_UPDATES", "Category: Updates"),
            ("CATEGORY_FORUMS", "Category: Forums"),
            ("CATEGORY_SOCIAL", "Category: Social"),
            ("CATEGORY_PROMOTIONS", "Category: Promotions"),
        ];
        for (id, name) in categories {
            choices.push(LabelChoice {
                id: id.to_string(),
                name: name.to_string(),
                is_category: true,
                active: current_labels.iter().any(|l| l == id),
            });
        }
        let mut user_labels: Vec<&Label> = all_labels
            .iter()
            .filter(|l| l.label_type.as_deref() == Some("user"))
            .collect();
        user_labels.sort_by_key(|a| a.name.to_lowercase());
        for l in user_labels {
            choices.push(LabelChoice {
                id: l.id.clone(),
                name: l.name.clone(),
                is_category: false,
                active: current_labels.iter().any(|cid| cid == &l.id),
            });
        }

        self.initial_active = choices.iter().map(|c| c.active).collect();
        self.choices = choices;
        self.thread_ids = thread_ids;
        self.selected = 0;
        self.scroll = 0;
        self.filter.clear();
        self.filtering = false;
        self.open = true;
    }

    fn visible_indices(&self) -> Vec<usize> {
        let needle = self.filter.to_ascii_lowercase();
        self.choices
            .iter()
            .enumerate()
            .filter(|(_, c)| needle.is_empty() || c.name.to_ascii_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LabelPickerAction {
        if !self.open {
            return LabelPickerAction::None;
        }
        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                    self.selected = 0;
                }
                KeyCode::Enter => {
                    self.filtering = false;
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.selected = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.filter.push(c);
                    self.selected = 0;
                }
                _ => {}
            }
            return LabelPickerAction::None;
        }

        let vis = self.visible_indices();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                LabelPickerAction::Close
            }
            KeyCode::Char('/') => {
                self.filtering = true;
                LabelPickerAction::None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !vis.is_empty() && self.selected + 1 < vis.len() {
                    self.selected += 1;
                }
                LabelPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                LabelPickerAction::None
            }
            KeyCode::Char(' ') => {
                if let Some(&idx) = vis.get(self.selected) {
                    let is_cat = self.choices[idx].is_category;
                    let new_state = !self.choices[idx].active;
                    if is_cat && new_state {
                        // Categories are mutually exclusive
                        for c in &mut self.choices {
                            if c.is_category {
                                c.active = false;
                            }
                        }
                    }
                    self.choices[idx].active = new_state;
                }
                LabelPickerAction::None
            }
            KeyCode::Enter => {
                let mut add = Vec::new();
                let mut remove = Vec::new();
                for (i, choice) in self.choices.iter().enumerate() {
                    let was = self.initial_active.get(i).copied().unwrap_or(false);
                    if choice.active && !was {
                        add.push(choice.id.clone());
                    } else if !choice.active && was {
                        remove.push(choice.id.clone());
                    }
                }
                // If user pressed Enter without toggling anything, toggle the highlighted item and apply
                if add.is_empty() && remove.is_empty() {
                    if let Some(&idx) = vis.get(self.selected) {
                        let choice = &self.choices[idx];
                        if choice.active {
                            remove.push(choice.id.clone());
                        } else {
                            if choice.is_category {
                                for c in &self.choices {
                                    if c.is_category && c.active {
                                        remove.push(c.id.clone());
                                    }
                                }
                            }
                            add.push(choice.id.clone());
                        }
                    }
                }
                self.open = false;
                if add.is_empty() && remove.is_empty() {
                    LabelPickerAction::Close
                } else {
                    LabelPickerAction::Apply {
                        thread_ids: self.thread_ids.clone(),
                        add,
                        remove,
                    }
                }
            }
            _ => LabelPickerAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 24 || area.height < 8 {
            return;
        }
        let popup = centered_rect(54, 65, area);
        Clear.render(popup, buf);

        let title = if self.filtering {
            format!(" Labels / Categories — Filter: {}▏ ", self.filter)
        } else {
            " Labels / Categories (Space toggle · ↵ apply · / filter · Esc cancel) ".to_string()
        };

        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let vis = self.visible_indices();
        if vis.is_empty() {
            Paragraph::new("No matching labels.")
                .style(theme::muted_style())
                .render(inner, buf);
            return;
        }

        let visible_rows = usize::from(inner.height);
        if self.selected >= vis.len() {
            self.selected = vis.len().saturating_sub(1);
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible_rows {
            self.scroll = self.selected + 1 - visible_rows;
        }

        let lines: Vec<Line<'static>> = vis
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(visible_rows)
            .map(|(v_idx, &c_idx)| {
                let c = &self.choices[c_idx];
                let mark = if c.active { "[x] " } else { "[ ] " };
                let row_style = if v_idx == self.selected {
                    theme::cursor_row_style()
                } else {
                    theme::modal_bg_style()
                };
                let mark_style = if c.active {
                    theme::success_style().add_modifier(Modifier::BOLD)
                } else {
                    theme::muted_style()
                };
                Line::from(vec![
                    Span::styled(mark, mark_style),
                    Span::styled(c.name.clone(), row_style),
                ])
                .style(row_style)
            })
            .collect();

        Paragraph::new(lines)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Gmail Server Search Modal (`S`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum SearchModalAction {
    None,
    Cancel,
    Submit(String),
}

#[derive(Debug, Clone)]
pub struct SearchModal {
    pub open: bool,
    pub input: ViInput,
    pub history_idx: Option<usize>,
    pub draft_before_history: String,
    pub autocomplete: Vec<Contact>,
    pub autocomplete_idx: usize,
    pub autocomplete_active: bool,
}

impl Default for SearchModal {
    fn default() -> Self {
        Self {
            open: false,
            input: ViInput::single_line()
                .with_placeholder("from:alice has:attachment newer_than:7d"),
            history_idx: None,
            draft_before_history: String::new(),
            autocomplete: Vec::new(),
            autocomplete_idx: 0,
            autocomplete_active: false,
        }
    }
}

impl SearchModal {
    pub fn open_with(&mut self, initial: &str) {
        self.input.set_text(initial);
        self.input.set_mode(ViMode::Insert);
        self.history_idx = None;
        self.draft_before_history = initial.to_string();
        self.autocomplete.clear();
        self.autocomplete_idx = 0;
        self.autocomplete_active = false;
        self.open = true;
    }

    pub fn refresh_autocomplete(&mut self, contacts: &ContactDirectory) {
        let text = self.input.text();
        if let Some((_, query)) = extract_search_operator_token(&text) {
            let matches: Vec<Contact> = contacts.search(query, 6).into_iter().cloned().collect();
            self.autocomplete_active = !matches.is_empty();
            self.autocomplete = matches;
            self.autocomplete_idx = 0;
        } else {
            self.autocomplete_active = false;
            self.autocomplete.clear();
        }
    }

    fn accept_autocomplete(&mut self) {
        let Some(contact) = self.autocomplete.get(self.autocomplete_idx).cloned() else {
            self.autocomplete_active = false;
            return;
        };
        let text = self.input.text();
        if let Some((op_start, _)) = extract_search_operator_token(&text) {
            let prefix = &text[..op_start];
            let token = &text[op_start..];
            if let Some(colon) = token.find(':') {
                let op = &token[..=colon];
                let updated = format!("{prefix}{op}{} ", contact.email);
                self.input.set_text(&updated);
                self.input.set_mode(ViMode::Insert);
                let len = updated.chars().count();
                for _ in 0..len {
                    let _ = self
                        .input
                        .handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
                }
            }
        }
        self.autocomplete_active = false;
        self.autocomplete.clear();
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        history: &[String],
        contacts: &ContactDirectory,
    ) -> SearchModalAction {
        if !self.open {
            return SearchModalAction::None;
        }

        // Autocomplete cycling (`Ctrl-n`/`Ctrl-p`) & accept (`Tab`)
        if self.autocomplete_active && !self.autocomplete.is_empty() {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('n') {
                self.autocomplete_idx = (self.autocomplete_idx + 1) % self.autocomplete.len();
                return SearchModalAction::None;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p') {
                self.autocomplete_idx =
                    (self.autocomplete_idx + self.autocomplete.len() - 1) % self.autocomplete.len();
                return SearchModalAction::None;
            }
            if key.code == KeyCode::Tab {
                self.accept_autocomplete();
                return SearchModalAction::None;
            }
        }

        // History navigation (`Up` / `Down`)
        match key.code {
            KeyCode::Up if !history.is_empty() => {
                let next_idx = match self.history_idx {
                    None => {
                        self.draft_before_history = self.input.text();
                        0
                    }
                    Some(i) => (i + 1).min(history.len() - 1),
                };
                self.history_idx = Some(next_idx);
                if let Some(entry) = history.get(next_idx) {
                    self.input.set_text(entry);
                    self.input.set_mode(ViMode::Insert);
                }
                self.autocomplete_active = false;
                return SearchModalAction::None;
            }
            KeyCode::Down if self.history_idx.is_some() => {
                let cur = self.history_idx.unwrap_or(0);
                if cur == 0 {
                    self.history_idx = None;
                    self.input.set_text(&self.draft_before_history);
                } else {
                    let prev = cur - 1;
                    self.history_idx = Some(prev);
                    if let Some(entry) = history.get(prev) {
                        self.input.set_text(entry);
                    }
                }
                self.input.set_mode(ViMode::Insert);
                self.autocomplete_active = false;
                return SearchModalAction::None;
            }
            _ => {}
        }

        let before = self.input.text();
        let action = self.input.handle_key(key);
        let after = self.input.text();
        if before != after {
            self.history_idx = None;
            self.refresh_autocomplete(contacts);
        }

        match action {
            ViAction::Submit => {
                let q = self.input.text().trim().to_string();
                self.open = false;
                self.autocomplete_active = false;
                if q.is_empty() {
                    SearchModalAction::Cancel
                } else {
                    SearchModalAction::Submit(q)
                }
            }
            ViAction::Escape => {
                self.open = false;
                self.autocomplete_active = false;
                SearchModalAction::Cancel
            }
            ViAction::Handled | ViAction::Ignored => SearchModalAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 24 || area.height < 5 {
            return None;
        }
        let popup = centered_fixed_rect(72, 5, area);
        Clear.render(popup, buf);

        let block = Block::default()
            .title(" Gmail Server Search (↵ search · ↑/↓ history · Tab contact · Esc cancel) ")
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let field_area = Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), 1);
        let cursor = self.input.render(field_area, buf, true);

        // Render operator contact autocomplete dropdown below modal
        if self.autocomplete_active && !self.autocomplete.is_empty() {
            let ac_h = (self.autocomplete.len() as u16 + 2).min(8);
            let ac_y = (popup.y + popup.height).min(area.y + area.height.saturating_sub(ac_h));
            if ac_y >= popup.y + popup.height && ac_y + ac_h <= area.y + area.height {
                let ac_rect = Rect::new(popup.x, ac_y, popup.width, ac_h);
                Clear.render(ac_rect, buf);
                let ac_block = Block::default()
                    .title(" Contacts (C-n/C-p cycle · Tab accept) ")
                    .borders(Borders::ALL)
                    .border_style(theme::focused_border_style())
                    .style(theme::modal_bg_style());
                let ac_inner = ac_block.inner(ac_rect);
                ac_block.render(ac_rect, buf);

                let lines: Vec<Line<'static>> = self
                    .autocomplete
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let style = if i == self.autocomplete_idx {
                            theme::cursor_row_style().add_modifier(Modifier::BOLD)
                        } else {
                            theme::modal_bg_style()
                        };
                        Line::from(Span::styled(c.display_formatted(), style))
                    })
                    .collect();
                Paragraph::new(lines)
                    .style(theme::modal_bg_style())
                    .render(ac_inner, buf);
            }
        }

        cursor
    }
}

/// If the trailing token in `query` starts with a Gmail contact operator (`from:`, `to:`, `cc:`,
/// `bcc:`, `deliveredto:`), return `(byte_start_of_token, value_after_colon)`.
fn extract_search_operator_token(query: &str) -> Option<(usize, &str)> {
    if query.ends_with(char::is_whitespace) {
        return None;
    }
    let start = query.rfind(char::is_whitespace).map_or(0, |idx| idx + 1);
    let token = &query[start..];
    let lower = token.to_ascii_lowercase();
    for op in ["from:", "to:", "cc:", "bcc:", "deliveredto:"] {
        if lower.starts_with(op) {
            return Some((start, &token[op.len()..]));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Google Docs Comment Reply Modal (`r` on Docs card)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum DocsReplyAction {
    None,
    Cancel,
    Submit {
        file_id: String,
        comment_id: String,
        content: String,
    },
}

#[derive(Debug, Clone)]
pub struct DocsReplyModal {
    pub open: bool,
    pub file_id: String,
    pub comment_id: String,
    pub doc_title: String,
    pub input: ViInput,
}

impl Default for DocsReplyModal {
    fn default() -> Self {
        Self {
            open: false,
            file_id: String::new(),
            comment_id: String::new(),
            doc_title: String::new(),
            input: ViInput::single_line()
                .with_placeholder("Write a reply to this Google Docs comment..."),
        }
    }
}

impl DocsReplyModal {
    pub fn open_for(&mut self, file_id: String, comment_id: String, doc_title: String) {
        self.file_id = file_id;
        self.comment_id = comment_id;
        self.doc_title = doc_title;
        self.input.clear();
        self.input.set_mode(ViMode::Insert);
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DocsReplyAction {
        if !self.open {
            return DocsReplyAction::None;
        }
        match self.input.handle_key(key) {
            ViAction::Submit => {
                let text = self.input.text().trim().to_string();
                self.open = false;
                if text.is_empty() {
                    DocsReplyAction::Cancel
                } else {
                    DocsReplyAction::Submit {
                        file_id: self.file_id.clone(),
                        comment_id: self.comment_id.clone(),
                        content: text,
                    }
                }
            }
            ViAction::Escape => {
                self.open = false;
                DocsReplyAction::Cancel
            }
            ViAction::Handled | ViAction::Ignored => DocsReplyAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 28 || area.height < 6 {
            return None;
        }
        let popup = centered_fixed_rect(68, 6, area);
        Clear.render(popup, buf);

        let title = format!(
            " Reply to Docs Comment: {} ",
            truncate_width(&self.doc_title, 36)
        );
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let hint = Line::from(Span::styled(
            "↵ to post reply · Esc to cancel",
            theme::muted_style(),
        ));
        buf.set_line(inner.x + 1, inner.y, &hint, inner.width.saturating_sub(2));

        let field_area = Rect::new(inner.x + 1, inner.y + 2, inner.width.saturating_sub(2), 1);
        self.input.render(field_area, buf, true)
    }
}

// ---------------------------------------------------------------------------
// Image / Attachment Preview Overlay (`i`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ImagePreviewOverlay {
    pub open: bool,
    pub filename: String,
    pub mime_type: String,
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub is_image: bool,
    pub last_rect: Option<Rect>,
    pub kitty_rendered: bool,
}

impl ImagePreviewOverlay {
    pub fn open_attachment(
        &mut self,
        filename: String,
        mime_type: String,
        path: PathBuf,
        bytes: Vec<u8>,
    ) {
        let lower_name = filename.to_ascii_lowercase();
        let is_image = mime_type.starts_with("image/")
            || lower_name.ends_with(".png")
            || lower_name.ends_with(".jpg")
            || lower_name.ends_with(".jpeg")
            || lower_name.ends_with(".gif")
            || lower_name.ends_with(".webp");
        self.filename = filename;
        self.mime_type = mime_type;
        self.path = path;
        self.bytes = bytes;
        self.is_image = is_image;
        self.kitty_rendered = false;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.kitty_rendered = false;
        self.last_rect = None;
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, kitty_supported: bool) {
        if !self.open || area.width < 24 || area.height < 8 {
            return;
        }
        let popup = centered_rect(76, 76, area);
        Clear.render(popup, buf);

        let title = format!(
            " Attachment: {} ({}) — [o] Open · [Esc] Close ",
            truncate_width(&self.filename, 32),
            format_bytes(self.bytes.len() as u64)
        );
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);
        self.last_rect = Some(inner);

        if !(self.is_image && kitty_supported) {
            let mut lines = vec![
                Line::default(),
                Line::from(Span::styled(
                    format!("Saved to: {}", self.path.display()),
                    theme::text_style(),
                )),
                Line::from(Span::styled(
                    format!("MIME type: {}", self.mime_type),
                    theme::subtext_style(),
                )),
                Line::default(),
            ];
            if self.is_image {
                lines.push(Line::from(Span::styled(
                    "Inline Kitty graphics preview is unavailable in this terminal.",
                    theme::warning_style(),
                )));
            }
            lines.push(Line::from(Span::styled(
                "Press [o] to open externally or [Esc] to close.",
                theme::info_style(),
            )));
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: false })
                .style(theme::modal_bg_style())
                .render(inner, buf);
        }
    }
}

// ---------------------------------------------------------------------------
// Help Modal Sections
// ---------------------------------------------------------------------------

pub fn build_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection::new(
            "Screen 1 — Inbox List",
            vec![
                HelpEntry::new("j / k", "Move cursor down / up"),
                HelpEntry::new("u / d", "Half-page scroll up / down"),
                HelpEntry::new("g / G", "Jump to top / bottom"),
                HelpEntry::new(".", "Jump to next unread thread"),
                HelpEntry::new("↵", "Open thread (or teaser tab)"),
                HelpEntry::new("1-8 / Tab / h,l", "Switch inbox tabs"),
                HelpEntry::new("D", "Dismiss focused teaser card"),
                HelpEntry::new("v", "Cycle layout (1-Row / 2-Row / Card)"),
                HelpEntry::new("f", "Toggle unread-only filter"),
                HelpEntry::new(
                    "/",
                    "Live local body filter (A-q toggle quotes · Tab ✦ NL Mode)",
                ),
                HelpEntry::new("S", "Gmail server search (↑/↓ history, Tab contact)"),
                HelpEntry::new("n", "Compose new email"),
                HelpEntry::new("r", "Quick reply to selected thread"),
                HelpEntry::new("A", "Archive thread(s)"),
                HelpEntry::new("c", "Move Category (+ optional Create Filter)"),
                HelpEntry::new("C", "Full label picker"),
                HelpEntry::new("#", "Move thread(s) to Trash"),
                HelpEntry::new("*", "Star / unstar thread(s)"),
                HelpEntry::new("m", "Toggle read / unread"),
                HelpEntry::new("U", "Undo last Archive / Trash / Read action"),
                HelpEntry::new(
                    "x / C-x / X",
                    "Toggle select / select all / clear selection",
                ),
                HelpEntry::new("O", "Open link picker modal"),
                HelpEntry::new("q", "✦ AI chord (qs summary · qw/qW Launch agy)"),
                HelpEntry::new("y", "Copy thread ID to clipboard (OSC 52)"),
                HelpEntry::new("R", "Force sync"),
                HelpEntry::new("L", "Open in-app OAuth Login modal"),
                HelpEntry::new("Esc", "Clear filter/selection or open Exit modal"),
            ],
        ),
        HelpSection::new(
            "Screen 2 — Thread Detail",
            vec![
                HelpEntry::new("Esc", "Back to Inbox"),
                HelpEntry::new("j / k", "Scroll down / up"),
                HelpEntry::new("u / d", "Half-page scroll up / down"),
                HelpEntry::new("g / G", "Top / bottom of thread"),
                HelpEntry::new("C-j / C-k", "Next / previous thread"),
                HelpEntry::new("n / p", "Next / previous message (or find match)"),
                HelpEntry::new("N", "Previous find match (or Calendar RSVP Decline)"),
                HelpEntry::new("/", "Find text in thread (auto-expands matches)"),
                HelpEntry::new("↵ / E", "Fold/unfold focused / all messages"),
                HelpEntry::new("Z", "Toggle folded quoted history"),
                HelpEntry::new("h / l", "Pan wide data tables horizontally"),
                HelpEntry::new("[ / ]", "Narrow / widen body reading width"),
                HelpEntry::new("r / a / f", "Reply / Reply All / Forward"),
                HelpEntry::new("e / v / S / D", "Draft: edit / Editor / send / discard"),
                HelpEntry::new("Y / M / N", "Calendar invite RSVP (Yes / Maybe / No)"),
                HelpEntry::new("K", "Open calendar invite in cal-dash"),
                HelpEntry::new("r / D (Docs)", "Reply to / Resolve Google Docs comment"),
                HelpEntry::new("i", "Download & preview attachment / image"),
                HelpEntry::new(
                    "A / c / C / * / #",
                    "Archive / Move Category / Labels / Star / Trash",
                ),
                HelpEntry::new("U", "Undo last Archive / Trash / Read action"),
                HelpEntry::new("m", "Mark unread & return to Inbox"),
                HelpEntry::new("O / y / R", "Link picker / Copy message ID / Refresh"),
                HelpEntry::new("q", "✦ AI chord (qs/qS summary · qr/qa draft · qw/qW agy)"),
            ],
        ),
        HelpSection::new(
            "Docked Composer",
            vec![
                HelpEntry::new("Tab / S-Tab", "Switch fields (To / Cc / Subject / Body)"),
                HelpEntry::new("C-↵", "Send email"),
                HelpEntry::new("C-o", "Save Gmail draft"),
                HelpEntry::new("C-v", "Edit in external editor"),
                HelpEntry::new("q (Normal)", "✦ AI Revise active draft (u undoes)"),
                HelpEntry::new("C-z", "Toggle quoted reply text"),
                HelpEntry::new("C-b", "Toggle Bcc field"),
                HelpEntry::new("Esc", "Close composer (prompts if modified)"),
            ],
        ),
    ]
}

// ---------------------------------------------------------------------------
// Move Category Modal (`c`) & Create Filter Modal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveCategoryAction {
    None,
    Close,
    MoveOnly {
        thread_ids: Vec<String>,
        target_name: String,
        target_label: String,
    },
    ProceedToFilter {
        thread_ids: Vec<String>,
        target_name: String,
        target_label: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct MoveCategoryModal {
    pub open: bool,
    pub thread_ids: Vec<String>,
    pub selected: usize,
    pub create_filter: bool,
}

impl MoveCategoryModal {
    pub fn open_for_threads(&mut self, thread_ids: Vec<String>) {
        self.thread_ids = thread_ids;
        self.selected = 0;
        self.create_filter = false;
        self.open = true;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> MoveCategoryAction {
        if !self.open {
            return MoveCategoryAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                MoveCategoryAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.selected + 1 < GMAIL_CATEGORY_LABELS.len() {
                    self.selected += 1;
                }
                MoveCategoryAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                MoveCategoryAction::None
            }
            KeyCode::Char(c @ '1'..='5') => {
                let idx = (c as usize) - ('1' as usize);
                if idx < GMAIL_CATEGORY_LABELS.len() {
                    self.selected = idx;
                }
                MoveCategoryAction::None
            }
            KeyCode::Char('f') | KeyCode::Char(' ') => {
                self.create_filter = !self.create_filter;
                MoveCategoryAction::None
            }
            KeyCode::Enter => {
                let (name, label) = GMAIL_CATEGORY_LABELS[self.selected];
                let thread_ids = self.thread_ids.clone();
                let create_filter = self.create_filter;
                self.open = false;
                if create_filter {
                    MoveCategoryAction::ProceedToFilter {
                        thread_ids,
                        target_name: name.to_string(),
                        target_label: label.to_string(),
                    }
                } else {
                    MoveCategoryAction::MoveOnly {
                        thread_ids,
                        target_name: name.to_string(),
                        target_label: label.to_string(),
                    }
                }
            }
            _ => MoveCategoryAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 36 || area.height < 12 {
            return;
        }
        let popup_w = area.width.saturating_sub(2).min(74);
        let popup = centered_fixed_rect(popup_w, 12, area);
        Clear.render(popup, buf);

        for y in popup.y..popup.y + popup.height {
            for x in popup.x..popup.x + popup.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(theme::modal_bg_style());
            }
        }

        let block = Block::default()
            .title(" Move to Category (1-5 / j,k · f filter · ↵ apply · Esc cancel) ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let mut lines: Vec<Line<'static>> = Vec::new();
        for (i, (name, _)) in GMAIL_CATEGORY_LABELS.iter().enumerate() {
            let is_sel = i == self.selected;
            let row_style = if is_sel {
                theme::cursor_row_style().add_modifier(Modifier::BOLD)
            } else {
                theme::modal_bg_style()
            };
            lines.push(
                Line::from(vec![
                    Span::styled(
                        if is_sel { " ▸ " } else { "   " },
                        Style::default().fg(theme::MOCHA_MAUVE),
                    ),
                    Span::styled(format!("[{}] ", i + 1), theme::key_hint_style()),
                    Span::styled((*name).to_string(), row_style),
                ])
                .style(row_style),
            );
        }
        lines.push(Line::default());
        let mark = if self.create_filter { "[x]" } else { "[ ]" };
        let mark_style = if self.create_filter {
            theme::success_style().add_modifier(Modifier::BOLD)
        } else {
            theme::muted_style()
        };
        lines.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(mark, mark_style),
            Span::styled(
                " Also create a persistent Gmail filter for future messages (f/Space)",
                theme::text_style().bg(Color::Reset),
            ),
        ]));

        Paragraph::new(lines)
            .style(theme::modal_bg_style())
            .render(inner, buf);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateFilterAction {
    None,
    Close,
    Submit {
        thread_ids: Vec<String>,
        target_name: String,
        target_label: String,
        query: String,
        apply_existing: bool,
        matching_thread_ids: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct CreateFilterModal {
    pub open: bool,
    pub thread_ids: Vec<String>,
    pub target_name: String,
    pub target_label: String,
    pub presets: Vec<FilterPreset>,
    pub selected_preset: usize,
    pub query_input: ViInput,
    pub apply_existing: bool,
    pub has_filter_scope: bool,
    pub counting: bool,
    pub match_count: Option<usize>,
    pub matching_thread_ids: Vec<String>,
    pub dirty_since: Option<Instant>,
    pub last_counted_query: String,
    pub spinner_tick: usize,
}

impl Default for CreateFilterModal {
    fn default() -> Self {
        Self {
            open: false,
            thread_ids: Vec::new(),
            target_name: String::new(),
            target_label: String::new(),
            presets: Vec::new(),
            selected_preset: 0,
            query_input: ViInput::single_line().with_placeholder("from:sender@example.com"),
            apply_existing: true,
            has_filter_scope: false,
            counting: false,
            match_count: None,
            matching_thread_ids: Vec::new(),
            dirty_since: None,
            last_counted_query: String::new(),
            spinner_tick: 0,
        }
    }
}

impl CreateFilterModal {
    pub const DEBOUNCE: Duration = Duration::from_millis(350);

    pub fn open_for(
        &mut self,
        thread_ids: Vec<String>,
        target_name: String,
        target_label: String,
        presets: Vec<FilterPreset>,
        has_filter_scope: bool,
    ) {
        let initial_query = presets.first().map(|p| p.query.clone()).unwrap_or_default();
        self.thread_ids = thread_ids;
        self.target_name = target_name;
        self.target_label = target_label;
        self.presets = presets;
        self.selected_preset = 0;
        self.query_input.set_text(&initial_query);
        self.query_input.set_mode(ViMode::Insert);
        self.apply_existing = true;
        self.has_filter_scope = has_filter_scope;
        self.counting = false;
        self.match_count = None;
        self.matching_thread_ids.clear();
        self.last_counted_query.clear();
        // Trigger immediate count on next tick
        self.dirty_since = Some(Instant::now() - Self::DEBOUNCE);
        self.spinner_tick = 0;
        self.open = true;
    }

    pub fn tick(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    pub fn take_due_count_query(&mut self) -> Option<String> {
        let since = self.dirty_since?;
        if since.elapsed() < Self::DEBOUNCE {
            return None;
        }
        self.dirty_since = None;
        let q = self.query_input.text().trim().to_string();
        if q.is_empty() || q == self.last_counted_query {
            return None;
        }
        self.last_counted_query = q.clone();
        self.counting = true;
        Some(q)
    }

    fn select_preset(&mut self, idx: usize) {
        if let Some(p) = self.presets.get(idx) {
            self.selected_preset = idx;
            self.query_input.set_text(&p.query);
            self.query_input.set_mode(ViMode::Insert);
            self.dirty_since = Some(Instant::now());
            self.match_count = None;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CreateFilterAction {
        if !self.open {
            return CreateFilterAction::None;
        }
        if dash_ui::terminal::is_submit_key(key) {
            return self.submit();
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('a') => {
                    self.apply_existing = !self.apply_existing;
                    return CreateFilterAction::None;
                }
                KeyCode::Char('q') => {
                    self.open = false;
                    return CreateFilterAction::Close;
                }
                _ => {}
            }
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            if let KeyCode::Char(c @ '1'..='4') = key.code {
                let idx = (c as usize) - ('1' as usize);
                self.select_preset(idx);
                return CreateFilterAction::None;
            }
        }
        match key.code {
            KeyCode::Up if !self.presets.is_empty() => {
                let prev = self.selected_preset.saturating_sub(1);
                self.select_preset(prev);
                return CreateFilterAction::None;
            }
            KeyCode::Down if !self.presets.is_empty() => {
                let next = (self.selected_preset + 1).min(self.presets.len() - 1);
                self.select_preset(next);
                return CreateFilterAction::None;
            }
            KeyCode::Char(' ') if self.query_input.mode() == ViMode::Normal => {
                self.apply_existing = !self.apply_existing;
                return CreateFilterAction::None;
            }
            _ => {}
        }

        let before = self.query_input.text();
        let act = self.query_input.handle_key(key);
        let after = self.query_input.text();
        if before != after {
            self.dirty_since = Some(Instant::now());
            self.match_count = None;
        }
        match act {
            ViAction::Submit => self.submit(),
            ViAction::Escape => {
                self.open = false;
                CreateFilterAction::Close
            }
            ViAction::Handled | ViAction::Ignored => CreateFilterAction::None,
        }
    }

    fn submit(&mut self) -> CreateFilterAction {
        let q = self.query_input.text().trim().to_string();
        if q.is_empty() {
            return CreateFilterAction::None;
        }
        self.open = false;
        CreateFilterAction::Submit {
            thread_ids: self.thread_ids.clone(),
            target_name: self.target_name.clone(),
            target_label: self.target_label.clone(),
            query: q,
            apply_existing: self.apply_existing,
            matching_thread_ids: self.matching_thread_ids.clone(),
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 42 || area.height < 14 {
            return None;
        }
        let popup_w = area.width.min(76);
        let popup_h = area.height.min(18);
        let popup = centered_fixed_rect(popup_w, popup_h, area);
        Clear.render(popup, buf);

        for y in popup.y..popup.y + popup.height {
            for x in popup.x..popup.x + popup.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(theme::modal_bg_style());
            }
        }

        let title = format!(" Create Gmail Filter → {} ", self.target_name);
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        let mut y = inner.y;
        let max_y = inner.y + inner.height;

        // Presets list
        if y < max_y {
            buf.set_line(
                x,
                y,
                &Line::from(Span::styled(
                    "Presets (↑/↓ or A-1..4):",
                    theme::muted_style().bg(Color::Reset),
                )),
                w,
            );
            y += 1;
        }
        for (i, preset) in self.presets.iter().take(4).enumerate() {
            if y >= max_y {
                break;
            }
            let is_sel = i == self.selected_preset;
            let row_style = if is_sel {
                theme::cursor_row_style().add_modifier(Modifier::BOLD)
            } else {
                theme::modal_bg_style()
            };
            let line = Line::from(vec![
                Span::styled(
                    if is_sel { "▸ " } else { "  " },
                    Style::default().fg(theme::MOCHA_MAUVE),
                ),
                Span::styled(format!("[{}] ", i + 1), theme::key_hint_style()),
                Span::styled(
                    truncate_width(&preset.label, usize::from(w).saturating_sub(8)),
                    row_style,
                ),
            ])
            .style(row_style);
            buf.set_line(x, y, &line, w);
            y += 1;
        }

        y = y.saturating_add(1);
        let mut cursor_pos = None;
        if y < max_y {
            let prompt = "Query: ";
            let pw = prompt.len() as u16;
            buf.set_line(
                x,
                y,
                &Line::from(Span::styled(
                    prompt,
                    theme::accent_style()
                        .bg(Color::Reset)
                        .add_modifier(Modifier::BOLD),
                )),
                pw,
            );
            let field_area = Rect::new(x + pw, y, w.saturating_sub(pw), 1);
            cursor_pos = self.query_input.render(field_area, buf, true);
            y += 2;
        }

        // Live match count status
        if y < max_y {
            let status_line = if self.counting {
                let frame = SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()];
                Line::from(Span::styled(
                    format!("{frame} Counting matching Inbox threads..."),
                    theme::info_style().bg(Color::Reset),
                ))
            } else if let Some(n) = self.match_count {
                Line::from(Span::styled(
                    format!("Matches {n} thread(s) in Inbox"),
                    theme::success_style().bg(Color::Reset),
                ))
            } else {
                Line::from(Span::styled(
                    "Type or pick a preset to preview matching Inbox count",
                    theme::muted_style().bg(Color::Reset),
                ))
            };
            buf.set_line(x, y, &status_line, w);
            y += 1;
        }

        // Apply to existing checkbox
        if y < max_y {
            let mark = if self.apply_existing { "[x]" } else { "[ ]" };
            let mstyle = if self.apply_existing {
                theme::success_style()
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::muted_style().bg(Color::Reset)
            };
            let cb_line = Line::from(vec![
                Span::styled(mark, mstyle),
                Span::styled(
                    " Also apply to existing matching inbox threads (C-a)",
                    theme::text_style().bg(Color::Reset),
                ),
            ]);
            buf.set_line(x, y, &cb_line, w);
            y += 2;
        }

        // Scope warning if gmail.settings.basic is not granted
        if !self.has_filter_scope && y < max_y {
            let warn = "⚠ gmail.settings.basic scope not granted — category move will still apply; press L and enable A-4 Filters to save persistent filters";
            let warn_area = Rect::new(x, y, w, max_y.saturating_sub(y + 1).max(1));
            Paragraph::new(warn)
                .style(theme::warning_style().bg(Color::Reset))
                .wrap(Wrap { trim: false })
                .render(warn_area, buf);
        }

        // Bottom hints
        if inner.height >= 2 {
            let hy = inner.y + inner.height - 1;
            let hints = Line::from(vec![
                Span::styled("↵", theme::key_hint_style()),
                Span::styled(" Apply  ", theme::key_label_style()),
                Span::styled("↑/↓", theme::key_hint_style()),
                Span::styled(" Preset  ", theme::key_label_style()),
                Span::styled("C-a", theme::key_hint_style()),
                Span::styled(" Existing  ", theme::key_label_style()),
                Span::styled("Esc", theme::key_hint_style()),
                Span::styled(" Cancel", theme::key_label_style()),
            ]);
            buf.set_line(x, hy, &hints, w);
        }

        cursor_pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gmail::FilterPresetKind;

    fn buf_text(buf: &Buffer) -> String {
        let mut s = String::new();
        for y in buf.area.y..buf.area.y + buf.area.height {
            for x in buf.area.x..buf.area.x + buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    #[test]
    fn move_category_modal_renders_transparent_and_toggles_filter() {
        let mut modal = MoveCategoryModal::default();
        modal.open_for_threads(vec!["t1".to_string()]);
        modal.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        modal.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(modal.create_filter);

        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 20));
        modal.render(buf.area, &mut buf);
        assert_eq!(buf[(40, 10)].bg, Color::Reset);
        assert!(buf_text(&buf).contains("Updates"));

        let act = modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            act,
            MoveCategoryAction::ProceedToFilter {
                thread_ids: vec!["t1".to_string()],
                target_name: "Updates".to_string(),
                target_label: "CATEGORY_UPDATES".to_string(),
            }
        );
    }

    #[test]
    fn create_filter_modal_renders_transparent_switches_presets_and_warns_missing_scope() {
        let presets = vec![
            FilterPreset {
                kind: FilterPresetKind::Sender,
                label: "Sender: alice@example.com".to_string(),
                query: "from:alice@example.com".to_string(),
            },
            FilterPreset {
                kind: FilterPresetKind::Domain,
                label: "Domain: @example.com".to_string(),
                query: "from:@example.com".to_string(),
            },
        ];
        let mut modal = CreateFilterModal::default();
        modal.open_for(
            vec!["t1".to_string()],
            "Updates".to_string(),
            "CATEGORY_UPDATES".to_string(),
            presets,
            false,
        );
        assert_eq!(modal.query_input.text(), "from:alice@example.com");

        // Down switches to Domain preset
        modal.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(modal.query_input.text(), "from:@example.com");

        let mut buf = Buffer::empty(Rect::new(0, 0, 84, 22));
        let cursor = modal.render(buf.area, &mut buf);
        assert!(cursor.is_some());
        assert_eq!(buf[(42, 18)].bg, Color::Reset);
        let text = buf_text(&buf);
        assert!(text.contains("gmail.settings.basic scope not granted"));
    }
}
