//! Docked bottom email composer with ViInput, contact autocomplete, and `$EDITOR` round-trip.

use std::fs;

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::footer::KeyHint;
use dash_ui::terminal::run_external_editor;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};

use crate::gmail::Message;
use crate::mime::OutgoingMessage;
use crate::parse::{html_to_editable_markdown, split_gmail_quote_html};
use crate::people::{Contact, ContactDirectory};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerMode {
    New,
    Reply,
    ReplyAll,
    Forward,
    EditDraft,
}

impl ComposerMode {
    pub fn title(&self) -> &'static str {
        match self {
            Self::New => "New Message",
            Self::Reply => "Reply",
            Self::ReplyAll => "Reply All",
            Self::Forward => "Forward",
            Self::EditDraft => "Edit Draft",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerField {
    To,
    Cc,
    Bcc,
    Subject,
    Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerAction {
    None,
    Send,
    SaveDraft,
    OpenExternalEditor,
    OpenAiRevise,
    RequestClose,
}

#[derive(Debug, Clone)]
pub struct ComposerState {
    pub open: bool,
    pub mode: ComposerMode,
    pub thread_id: Option<String>,
    pub draft_id: Option<String>,
    pub draft_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub focus: ComposerField,
    pub show_bcc: bool,
    pub to: ViInput,
    pub cc: ViInput,
    pub bcc: ViInput,
    pub subject: ViInput,
    pub body: ViInput,
    pub quoted_text: Option<String>,
    pub preserved_quote_html: Option<String>,
    pub include_quote: bool,
    pub dirty: bool,
    pub autocomplete: Vec<Contact>,
    pub autocomplete_idx: usize,
    pub autocomplete_active: bool,
    pub autocomplete_is_mention: bool,
}

impl Default for ComposerState {
    fn default() -> Self {
        Self::new()
    }
}

impl ComposerState {
    pub fn new() -> Self {
        Self {
            open: false,
            mode: ComposerMode::New,
            thread_id: None,
            draft_id: None,
            draft_message_id: None,
            in_reply_to: None,
            references: Vec::new(),
            focus: ComposerField::To,
            show_bcc: false,
            to: ViInput::single_line().with_placeholder("recipient@example.com"),
            cc: ViInput::single_line().with_placeholder("cc@example.com"),
            bcc: ViInput::single_line().with_placeholder("bcc@example.com"),
            subject: ViInput::single_line().with_placeholder("Subject"),
            body: ViInput::new(true, ViMode::Insert)
                .with_placeholder("Write in Markdown... (C-↵ send, C-v Editor)"),
            quoted_text: None,
            preserved_quote_html: None,
            include_quote: false,
            dirty: false,
            autocomplete: Vec::new(),
            autocomplete_idx: 0,
            autocomplete_active: false,
            autocomplete_is_mention: false,
        }
    }

    pub fn open_new(&mut self) {
        *self = Self::new();
        self.open = true;
        self.mode = ComposerMode::New;
        self.focus = ComposerField::To;
        self.to.set_mode(ViMode::Insert);
    }

    pub fn open_reply(
        &mut self,
        thread_id: &str,
        msg: &Message,
        reply_all: bool,
        self_email: Option<&str>,
    ) {
        *self = Self::new();
        self.open = true;
        self.mode = if reply_all {
            ComposerMode::ReplyAll
        } else {
            ComposerMode::Reply
        };
        self.thread_id = Some(thread_id.to_string());
        self.in_reply_to = msg.message_id_header().map(ToOwned::to_owned);

        let mut refs: Vec<String> = msg
            .references_header()
            .map(|r| r.split_whitespace().map(ToOwned::to_owned).collect())
            .unwrap_or_default();
        if let Some(mid) = msg.message_id_header() {
            if !refs.iter().any(|r| r == mid) {
                refs.push(mid.to_string());
            }
        }
        self.references = refs;

        let reply_target = msg.reply_to().unwrap_or_else(|| msg.from());
        self.to.set_text(reply_target);

        if reply_all {
            let self_lc = self_email.map(str::to_ascii_lowercase).unwrap_or_default();
            let mut cc_list = Vec::new();
            for header in [msg.to(), msg.cc()] {
                for (name, email) in crate::people::parse_email_addresses(header) {
                    let email_lc = email.to_ascii_lowercase();
                    if !self_lc.is_empty() && email_lc == self_lc {
                        continue;
                    }
                    if reply_target.to_ascii_lowercase().contains(&email_lc) {
                        continue;
                    }
                    let formatted = match name {
                        Some(n) if !n.is_empty() => format!("{n} <{email}>"),
                        _ => email,
                    };
                    if !cc_list.contains(&formatted) {
                        cc_list.push(formatted);
                    }
                }
            }
            if !cc_list.is_empty() {
                self.cc.set_text(&cc_list.join(", "));
            }
        }

        let subj = msg.subject();
        let reply_subj = if subj.to_ascii_lowercase().starts_with("re:") {
            subj.to_string()
        } else {
            format!("Re: {subj}")
        };
        self.subject.set_text(&reply_subj);

        let bodies = msg.extract_bodies();
        let plain = bodies
            .plain
            .unwrap_or_else(|| msg.snippet.clone())
            .trim()
            .to_string();
        if !plain.is_empty() {
            let quoted: String = plain
                .lines()
                .map(|l| format!("> {l}"))
                .collect::<Vec<_>>()
                .join("\n");
            let header = format!("On {}, {} wrote:\n", msg.date_header(), msg.from());
            self.quoted_text = Some(format!("{header}{quoted}"));
            self.include_quote = false;
        }

        self.focus = ComposerField::Body;
        self.body.set_mode(ViMode::Insert);
    }

    pub fn open_forward(&mut self, msg: &Message) {
        *self = Self::new();
        self.open = true;
        self.mode = ComposerMode::Forward;

        let subj = msg.subject();
        let fwd_subj = if subj.to_ascii_lowercase().starts_with("fwd:") {
            subj.to_string()
        } else {
            format!("Fwd: {subj}")
        };
        self.subject.set_text(&fwd_subj);

        let bodies = msg.extract_bodies();
        let plain = bodies.plain.unwrap_or_else(|| msg.snippet.clone());
        let fwd_block = format!(
            "\n\n---------- Forwarded message ---------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}\n\n{}",
            msg.from(),
            msg.date_header(),
            msg.subject(),
            msg.to(),
            plain
        );
        self.body.set_text(&fwd_block);
        self.focus = ComposerField::To;
        self.to.set_mode(ViMode::Insert);
    }

    pub fn open_edit_draft(&mut self, thread_id: &str, msg: &Message, draft_id: Option<String>) {
        *self = Self::new();
        self.open = true;
        self.mode = ComposerMode::EditDraft;
        self.thread_id = Some(thread_id.to_string());
        self.draft_id = draft_id;
        self.draft_message_id = Some(msg.id.clone());
        self.to.set_text(msg.to());
        self.cc.set_text(msg.cc());
        if let Some(bcc) = msg.header("Bcc") {
            if !bcc.trim().is_empty() {
                self.show_bcc = true;
                self.bcc.set_text(bcc);
            }
        }
        self.subject.set_text(msg.subject());
        let bodies = msg.extract_bodies();
        let body_text = if let Some(ref html) = bodies.html {
            let (main_html, quote_html) = split_gmail_quote_html(html);
            self.preserved_quote_html = quote_html;
            self.include_quote = self.preserved_quote_html.is_some();
            let md = html_to_editable_markdown(&main_html);
            if md.trim().is_empty() {
                bodies.plain.unwrap_or_else(|| msg.snippet.clone())
            } else {
                md
            }
        } else {
            bodies.plain.unwrap_or_else(|| msg.snippet.clone())
        };
        self.body.set_text(&body_text);
        self.focus = ComposerField::Body;
        self.body.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.dirty = false;
        self.autocomplete_active = false;
    }

    /// Replace the body text while preserving `ViInput` undo history so `u` reverts to prior draft.
    pub fn replace_body_preserving_undo(&mut self, text: &str) {
        self.body.replace_text_preserving_undo(text);
        self.focus = ComposerField::Body;
        self.dirty = true;
    }

    pub fn active_input(&self) -> &ViInput {
        match self.focus {
            ComposerField::To => &self.to,
            ComposerField::Cc => &self.cc,
            ComposerField::Bcc => &self.bcc,
            ComposerField::Subject => &self.subject,
            ComposerField::Body => &self.body,
        }
    }

    pub fn active_input_mut(&mut self) -> &mut ViInput {
        match self.focus {
            ComposerField::To => &mut self.to,
            ComposerField::Cc => &mut self.cc,
            ComposerField::Bcc => &mut self.bcc,
            ComposerField::Subject => &mut self.subject,
            ComposerField::Body => &mut self.body,
        }
    }

    pub fn next_field(&mut self) {
        self.autocomplete_active = false;
        self.focus = match self.focus {
            ComposerField::To => ComposerField::Cc,
            ComposerField::Cc => {
                if self.show_bcc {
                    ComposerField::Bcc
                } else {
                    ComposerField::Subject
                }
            }
            ComposerField::Bcc => ComposerField::Subject,
            ComposerField::Subject => ComposerField::Body,
            ComposerField::Body => ComposerField::To,
        };
    }

    pub fn prev_field(&mut self) {
        self.autocomplete_active = false;
        self.focus = match self.focus {
            ComposerField::To => ComposerField::Body,
            ComposerField::Cc => ComposerField::To,
            ComposerField::Bcc => ComposerField::Cc,
            ComposerField::Subject => {
                if self.show_bcc {
                    ComposerField::Bcc
                } else {
                    ComposerField::Cc
                }
            }
            ComposerField::Body => ComposerField::Subject,
        };
    }

    pub fn build_outgoing(&self, from: Option<String>) -> OutgoingMessage {
        let mut markdown_body = self.body.text();
        if self.include_quote {
            if let Some(ref quoted) = self.quoted_text {
                if !markdown_body.is_empty() && !markdown_body.ends_with('\n') {
                    markdown_body.push('\n');
                }
                markdown_body.push('\n');
                markdown_body.push_str(quoted);
            }
        }

        OutgoingMessage {
            from,
            to: split_addresses(&self.to.text()),
            cc: split_addresses(&self.cc.text()),
            bcc: split_addresses(&self.bcc.text()),
            subject: self.subject.text().trim().to_string(),
            markdown_body,
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            preserved_quote_html: if self.include_quote {
                self.preserved_quote_html.clone()
            } else {
                None
            },
        }
    }

    /// Handle a key event inside the composer.
    pub fn handle_key(&mut self, key: KeyEvent, contacts: &ContactDirectory) -> ComposerAction {
        if dash_ui::terminal::is_submit_key(key) {
            return ComposerAction::Send;
        }
        // Global composer shortcuts
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('o') => return ComposerAction::SaveDraft,
                KeyCode::Char('v') => return ComposerAction::OpenExternalEditor,
                KeyCode::Char('z') => {
                    if self.quoted_text.is_some() || self.preserved_quote_html.is_some() {
                        self.include_quote = !self.include_quote;
                        self.dirty = true;
                    }
                    return ComposerAction::None;
                }
                KeyCode::Char('b') => {
                    self.show_bcc = !self.show_bcc;
                    if self.show_bcc {
                        self.focus = ComposerField::Bcc;
                    } else if self.focus == ComposerField::Bcc {
                        self.focus = ComposerField::Subject;
                    }
                    return ComposerAction::None;
                }
                _ => {}
            }
        }

        // Normal-mode `q` triggers `✦ AI Revise`
        if self.active_input().mode() == ViMode::Normal
            && key.code == KeyCode::Char('q')
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            return ComposerAction::OpenAiRevise;
        }

        // Autocomplete navigation when popup is visible
        if self.autocomplete_active && !self.autocomplete.is_empty() {
            match key.code {
                KeyCode::Down => {
                    self.autocomplete_idx = (self.autocomplete_idx + 1) % self.autocomplete.len();
                    return ComposerAction::None;
                }
                KeyCode::Up => {
                    self.autocomplete_idx = (self.autocomplete_idx + self.autocomplete.len() - 1)
                        % self.autocomplete.len();
                    return ComposerAction::None;
                }
                KeyCode::Tab | KeyCode::Enter => {
                    self.accept_autocomplete();
                    self.dirty = true;
                    return ComposerAction::None;
                }
                KeyCode::Esc => {
                    self.autocomplete_active = false;
                    return ComposerAction::None;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Tab => {
                self.next_field();
                return ComposerAction::None;
            }
            KeyCode::BackTab => {
                self.prev_field();
                return ComposerAction::None;
            }
            _ => {}
        }

        let before = self.active_input().text();
        let action = self.active_input_mut().handle_key(key);
        let after = self.active_input().text();
        if before != after {
            self.dirty = true;
            self.refresh_autocomplete(contacts);
        }

        match action {
            ViAction::Submit => {
                if self.focus != ComposerField::Body {
                    self.next_field();
                }
                ComposerAction::None
            }
            ViAction::Escape => ComposerAction::RequestClose,
            ViAction::Handled | ViAction::Ignored => ComposerAction::None,
        }
    }

    fn refresh_autocomplete(&mut self, contacts: &ContactDirectory) {
        match self.focus {
            ComposerField::To | ComposerField::Cc | ComposerField::Bcc => {
                let text = self.active_input().text();
                let token = text.rsplit(',').next().unwrap_or("").trim();
                if token.len() >= 2 {
                    let matches: Vec<Contact> =
                        contacts.search(token, 6).into_iter().cloned().collect();
                    self.autocomplete_active = !matches.is_empty();
                    self.autocomplete = matches;
                    self.autocomplete_idx = 0;
                    self.autocomplete_is_mention = false;
                } else {
                    self.autocomplete_active = false;
                    self.autocomplete.clear();
                }
            }
            ComposerField::Body => {
                let text = self.body.text();
                let (row, col) = self.body.cursor();
                if let Some(line) = text.split('\n').nth(row) {
                    let prefix: String = line.chars().take(col).collect();
                    if let Some(at_pos) = prefix.rfind('@') {
                        let query = &prefix[at_pos + 1..];
                        if !query.is_empty() && !query.contains(char::is_whitespace) {
                            let matches: Vec<Contact> =
                                contacts.search(query, 6).into_iter().cloned().collect();
                            self.autocomplete_active = !matches.is_empty();
                            self.autocomplete = matches;
                            self.autocomplete_idx = 0;
                            self.autocomplete_is_mention = true;
                            return;
                        }
                    }
                }
                self.autocomplete_active = false;
                self.autocomplete.clear();
            }
            ComposerField::Subject => {
                self.autocomplete_active = false;
                self.autocomplete.clear();
            }
        }
    }

    fn accept_autocomplete(&mut self) {
        let Some(contact) = self.autocomplete.get(self.autocomplete_idx).cloned() else {
            self.autocomplete_active = false;
            return;
        };

        if self.autocomplete_is_mention && self.focus == ComposerField::Body {
            let text = self.body.text();
            let (row, col) = self.body.cursor();
            let mut lines: Vec<String> = text.split('\n').map(ToOwned::to_owned).collect();
            if let Some(line) = lines.get_mut(row) {
                let chars: Vec<char> = line.chars().collect();
                let prefix: String = chars[..col.min(chars.len())].iter().collect();
                let suffix: String = chars[col.min(chars.len())..].iter().collect();
                if let Some(at_pos) = prefix.rfind('@') {
                    let mention = contact.name.as_deref().unwrap_or(&contact.email);
                    let new_line = format!("{}@{} {}", &prefix[..at_pos], mention, suffix);
                    *line = new_line;
                }
            }
            self.body.set_text(&lines.join("\n"));
            self.body.set_mode(ViMode::Insert);
        } else {
            let formatted = contact.display_formatted();
            let current = self.active_input().text();
            let updated = if let Some(last_comma) = current.rfind(',') {
                format!("{}, {}, ", &current[..last_comma], formatted)
            } else {
                format!("{formatted}, ")
            };
            self.active_input_mut().set_text(&updated);
            self.active_input_mut().set_mode(ViMode::Insert);
        }

        self.autocomplete_active = false;
        self.autocomplete.clear();
    }

    /// Suspend TUI, edit composer headers + Markdown body in `$EDITOR`, and reload fields.
    pub fn edit_in_external_editor(&mut self, editor_override: Option<&str>) -> Result<()> {
        let tmp_path =
            std::env::temp_dir().join(format!("gmail-dash-compose-{}.md", std::process::id()));

        let mut content = String::new();
        content.push_str(&format!("To: {}\n", self.to.text().trim()));
        content.push_str(&format!("Cc: {}\n", self.cc.text().trim()));
        if self.show_bcc || !self.bcc.text().trim().is_empty() {
            content.push_str(&format!("Bcc: {}\n", self.bcc.text().trim()));
        }
        content.push_str(&format!("Subject: {}\n", self.subject.text().trim()));
        content.push('\n');
        content.push_str(&self.body.text());

        fs::write(&tmp_path, &content)
            .with_context(|| format!("failed to write temp draft {}", tmp_path.display()))?;

        let res = run_external_editor(&tmp_path, editor_override);
        if res.is_ok() {
            if let Ok(edited) = fs::read_to_string(&tmp_path) {
                self.apply_external_editor_text(&edited);
                self.dirty = true;
            }
        }
        let _ = fs::remove_file(&tmp_path);
        res
    }

    pub fn apply_external_editor_text(&mut self, raw: &str) {
        let mut in_headers = true;
        let mut body_lines = Vec::new();

        for line in raw.lines() {
            if in_headers {
                if line.trim().is_empty() {
                    in_headers = false;
                    continue;
                }
                if let Some(val) = line.strip_prefix("To:") {
                    self.to.set_text(val.trim());
                    continue;
                }
                if let Some(val) = line.strip_prefix("Cc:") {
                    self.cc.set_text(val.trim());
                    continue;
                }
                if let Some(val) = line.strip_prefix("Bcc:") {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        self.show_bcc = true;
                    }
                    self.bcc.set_text(trimmed);
                    continue;
                }
                if let Some(val) = line.strip_prefix("Subject:") {
                    self.subject.set_text(val.trim());
                    continue;
                }
                // Non-header line means body started without blank line
                in_headers = false;
                body_lines.push(line);
            } else {
                body_lines.push(line);
            }
        }

        self.body.set_text(&body_lines.join("\n"));
        self.body.set_mode(ViMode::Insert);
    }

    /// Context-sensitive footer key hints for the docked composer.
    pub fn footer_hints(&self) -> Vec<KeyHint> {
        vec![
            KeyHint::enabled("C-↵", "Send"),
            KeyHint::enabled("C-o", "Save Draft"),
            KeyHint::enabled("C-v", "Editor"),
            KeyHint::enabled("q", "✦ Revise (Norm)"),
            KeyHint::enabled("Tab", "Next Field"),
            KeyHint::new(
                "C-z",
                if self.include_quote {
                    "Hide Quote"
                } else {
                    "Include Quote"
                },
                self.quoted_text.is_some() || self.preserved_quote_html.is_some(),
            ),
            KeyHint::enabled("C-b", "Bcc"),
            KeyHint::enabled("Esc", "Close"),
        ]
    }

    /// Render the docked composer into `area`. Returns the cursor position `(x, y)` if focused.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.height < 6 || area.width < 20 {
            return None;
        }

        Clear.render(area, buf);

        let mode_badge = match self.active_input().mode() {
            ViMode::Insert => "INSERT",
            ViMode::Normal => "NORMAL",
        };
        let quote_indicator = if self.quoted_text.is_some() || self.preserved_quote_html.is_some() {
            if self.include_quote {
                " · Quote: ON"
            } else {
                " · Quote: hidden (C-z)"
            }
        } else {
            ""
        };
        let title = format!(
            " {} [{}]{} ",
            self.mode.title(),
            mode_badge,
            quote_indicator
        );

        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::draft_card_style());
        let inner = block.inner(area);
        block.render(area, buf);

        let mut constraints = vec![
            Constraint::Length(1), // To
            Constraint::Length(1), // Cc
        ];
        if self.show_bcc {
            constraints.push(Constraint::Length(1)); // Bcc
        }
        constraints.push(Constraint::Length(1)); // Subject
        constraints.push(Constraint::Length(1)); // Divider
        constraints.push(Constraint::Min(2)); // Body

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(inner);

        let mut row_idx = 0;
        let mut cursor_pos = None;

        if let Some(c) = render_header_field(
            rows[row_idx],
            buf,
            "To:      ",
            &mut self.to,
            self.focus == ComposerField::To,
        ) {
            cursor_pos = Some(c);
        }
        row_idx += 1;

        if let Some(c) = render_header_field(
            rows[row_idx],
            buf,
            "Cc:      ",
            &mut self.cc,
            self.focus == ComposerField::Cc,
        ) {
            cursor_pos = Some(c);
        }
        row_idx += 1;

        if self.show_bcc {
            if let Some(c) = render_header_field(
                rows[row_idx],
                buf,
                "Bcc:     ",
                &mut self.bcc,
                self.focus == ComposerField::Bcc,
            ) {
                cursor_pos = Some(c);
            }
            row_idx += 1;
        }

        if let Some(c) = render_header_field(
            rows[row_idx],
            buf,
            "Subject: ",
            &mut self.subject,
            self.focus == ComposerField::Subject,
        ) {
            cursor_pos = Some(c);
        }
        row_idx += 1;

        // Subtle horizontal divider
        let divider = "─".repeat(usize::from(rows[row_idx].width));
        buf.set_line(
            rows[row_idx].x,
            rows[row_idx].y,
            &Line::from(Span::styled(divider, theme::border_style())),
            rows[row_idx].width,
        );
        row_idx += 1;

        let body_area = rows[row_idx];
        if let Some(c) = self
            .body
            .render(body_area, buf, self.focus == ComposerField::Body)
        {
            cursor_pos = Some(c);
        }

        // Autocomplete popup overlaid above or inside composer
        if self.autocomplete_active && !self.autocomplete.is_empty() {
            let popup_h = (self.autocomplete.len() as u16 + 2).min(8);
            let popup_w = inner.width.min(54);
            let popup_y = area.y.saturating_sub(popup_h);
            let popup_area = Rect::new(inner.x + 9.min(inner.width / 4), popup_y, popup_w, popup_h);
            Clear.render(popup_area, buf);

            let ac_block = Block::default()
                .title(" Contacts (Tab/↵ accept) ")
                .borders(Borders::ALL)
                .border_style(theme::focused_border_style())
                .style(theme::modal_bg_style());
            let ac_inner = ac_block.inner(popup_area);
            ac_block.render(popup_area, buf);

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

        cursor_pos
    }
}

fn render_header_field(
    area: Rect,
    buf: &mut Buffer,
    label: &str,
    input: &mut ViInput,
    focused: bool,
) -> Option<(u16, u16)> {
    let label_w = label.len() as u16;
    if area.width <= label_w + 1 {
        return None;
    }
    let label_style = if focused {
        Style::default()
            .fg(theme::MOCHA_LAVENDER)
            .add_modifier(Modifier::BOLD)
    } else {
        theme::muted_style()
    };
    buf.set_line(
        area.x,
        area.y,
        &Line::from(Span::styled(label, label_style)),
        label_w,
    );

    let field_area = Rect::new(area.x + label_w, area.y, area.width - label_w, 1);
    input.render(field_area, buf, focused)
}

pub fn split_addresses(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_editor_round_trip_parses_headers_and_body() {
        let mut c = ComposerState::new();
        c.open_new();
        c.apply_external_editor_text(
            "To: alice@example.com\nCc: bob@example.com\nBcc: audit@example.com\nSubject: Weekly Sync\n\nHello **team**,\n\n- Update 1",
        );
        assert_eq!(c.to.text(), "alice@example.com");
        assert_eq!(c.cc.text(), "bob@example.com");
        assert!(c.show_bcc);
        assert_eq!(c.bcc.text(), "audit@example.com");
        assert_eq!(c.subject.text(), "Weekly Sync");
        assert_eq!(c.body.text(), "Hello **team**,\n\n- Update 1");
    }

    #[test]
    fn open_edit_draft_converts_html_to_markdown_and_preserves_quote_html() {
        use crate::gmail::{Header, MessagePart, MessagePartBody};
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;

        let html = r#"<p>Hello <strong>Alice</strong></p><div class="gmail_quote"><p>On Mon, Bob wrote:</p></div>"#;
        let msg = Message {
            id: "m_draft".to_string(),
            thread_id: "t1".to_string(),
            label_ids: vec!["DRAFT".to_string()],
            snippet: "Hello Alice".to_string(),
            history_id: None,
            internal_date: None,
            payload: Some(MessagePart {
                part_id: None,
                mime_type: Some("text/html".to_string()),
                filename: None,
                headers: vec![
                    Header {
                        name: "To".to_string(),
                        value: "alice@example.com".to_string(),
                    },
                    Header {
                        name: "Subject".to_string(),
                        value: "Re: Plan".to_string(),
                    },
                ],
                body: Some(MessagePartBody {
                    attachment_id: None,
                    size: html.len() as u64,
                    data: Some(URL_SAFE_NO_PAD.encode(html.as_bytes())),
                }),
                parts: Vec::new(),
            }),
            size_estimate: None,
        };

        let mut c = ComposerState::new();
        c.open_edit_draft("t1", &msg, Some("d1".to_string()));
        assert!(c.body.text().contains("**Alice**"));
        assert!(c.preserved_quote_html.is_some());
        assert!(c.include_quote);

        let outgoing = c.build_outgoing(Some("me@example.com".to_string()));
        assert!(outgoing
            .preserved_quote_html
            .as_deref()
            .is_some_and(|q| q.contains("gmail_quote")));

        // Toggling include_quote off omits preserved_quote_html
        c.include_quote = false;
        let outgoing_no_quote = c.build_outgoing(Some("me@example.com".to_string()));
        assert!(outgoing_no_quote.preserved_quote_html.is_none());
    }
}
