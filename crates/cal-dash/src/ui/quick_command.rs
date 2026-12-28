//! Natural-language Quick Command modal (`q`, `88×22`) backed by `agy -p`.

use chrono::NaiveDate;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};

use crate::config::icons;
use crate::contacts::{apply_at_mention_completion, Contact, ContactAutocomplete};
use crate::models::{CalendarEvent, EventFormDraft};
use crate::nl_command::{ResolvedNlAction, ResolvedNlPlan};
use crate::ui::status_bar::truncate_display;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QuickCommandPhase {
    #[default]
    Input,
    Thinking {
        request_id: u64,
    },
    Preview,
}

#[derive(Debug, Clone)]
pub enum QuickCommandAction {
    None,
    Close,
    SubmitPrompt {
        request_id: u64,
        prompt_text: String,
    },
    ExecutePlan {
        actions: Vec<ResolvedNlAction>,
        notify_guests: bool,
    },
    OpenInEventForm(Box<EventFormDraft>),
}

#[derive(Debug, Clone)]
pub struct QuickCommandModal {
    pub open: bool,
    pub phase: QuickCommandPhase,
    pub next_request_id: u64,
    pub prompt_input: ViInput,
    pub autocomplete: ContactAutocomplete,
    pub plan: Option<ResolvedNlPlan>,
    pub selected_action_idx: usize,
    pub error: Option<String>,
    pub clarification: Option<String>,
}

impl Default for QuickCommandModal {
    fn default() -> Self {
        Self {
            open: false,
            phase: QuickCommandPhase::Input,
            next_request_id: 1,
            prompt_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Describe what to add, move, cancel, or RSVP (use @ to mention)"),
            autocomplete: ContactAutocomplete::default(),
            plan: None,
            selected_action_idx: 0,
            error: None,
            clarification: None,
        }
    }
}

impl QuickCommandModal {
    pub fn open(&mut self) {
        self.open = true;
        self.phase = QuickCommandPhase::Input;
        self.prompt_input.set_text("");
        self.prompt_input.set_mode(ViMode::Insert);
        self.autocomplete.clear();
        self.plan = None;
        self.selected_action_idx = 0;
        self.error = None;
        self.clarification = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.phase = QuickCommandPhase::Input;
        self.autocomplete.clear();
    }

    pub fn active_request_id(&self) -> Option<u64> {
        match self.phase {
            QuickCommandPhase::Thinking { request_id } => Some(request_id),
            _ => None,
        }
    }

    /// Receive a completed `agy -p` plan response (ignoring stale `request_id`s).
    pub fn receive_plan(&mut self, request_id: u64, result: Result<ResolvedNlPlan, String>) {
        if self.active_request_id() != Some(request_id) {
            return;
        }
        match result {
            Ok(resolved) => {
                if let Some(ref clar) = resolved.clarification {
                    self.clarification = Some(clar.clone());
                    self.error = None;
                    self.plan = None;
                    self.phase = QuickCommandPhase::Input;
                    self.prompt_input.set_mode(ViMode::Insert);
                    return;
                }
                if resolved.items.is_empty() {
                    let msg = if !resolved.warnings.is_empty() {
                        resolved.warnings.join("; ")
                    } else if !resolved.summary.trim().is_empty() {
                        resolved.summary.clone()
                    } else {
                        "No executable calendar actions were planned.".to_string()
                    };
                    self.error = Some(msg);
                    self.plan = None;
                    self.phase = QuickCommandPhase::Input;
                    self.prompt_input.set_mode(ViMode::Insert);
                    return;
                }
                self.error = None;
                self.clarification = None;
                self.selected_action_idx = 0;
                self.plan = Some(resolved);
                self.phase = QuickCommandPhase::Preview;
            }
            Err(err) => {
                self.error = Some(err);
                self.plan = None;
                self.phase = QuickCommandPhase::Input;
                self.prompt_input.set_mode(ViMode::Insert);
            }
        }
    }

    pub fn handle_paste(&mut self, text: &str) {
        if self.open && self.phase == QuickCommandPhase::Input {
            self.prompt_input.insert_str(text.trim());
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, contacts: &[Contact]) -> QuickCommandAction {
        if !self.open {
            return QuickCommandAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match self.phase {
            QuickCommandPhase::Thinking { .. } => {
                if key.code == KeyCode::Esc {
                    self.phase = QuickCommandPhase::Input;
                    self.prompt_input.set_mode(ViMode::Insert);
                    self.error = Some("Cancelled".to_string());
                }
                QuickCommandAction::None
            }
            QuickCommandPhase::Input => {
                if self.autocomplete.is_visible() {
                    match key.code {
                        KeyCode::Down => {
                            self.autocomplete.move_next();
                            return QuickCommandAction::None;
                        }
                        KeyCode::Up => {
                            self.autocomplete.move_prev();
                            return QuickCommandAction::None;
                        }
                        KeyCode::Char('n') if ctrl => {
                            self.autocomplete.move_next();
                            return QuickCommandAction::None;
                        }
                        KeyCode::Char('p') if ctrl => {
                            self.autocomplete.move_prev();
                            return QuickCommandAction::None;
                        }
                        KeyCode::Tab => {
                            if let Some(c) = self.autocomplete.selected_contact().cloned() {
                                let cur = self.prompt_input.text();
                                let col = self.prompt_input.cursor().1;
                                if let Some((new_line, new_col)) =
                                    apply_at_mention_completion(&cur, col, &c.mention_handle())
                                {
                                    self.prompt_input.set_text(&new_line);
                                    self.prompt_input.set_cursor(0, new_col);
                                    self.prompt_input.set_mode(ViMode::Insert);
                                }
                                self.autocomplete.clear();
                            }
                            return QuickCommandAction::None;
                        }
                        KeyCode::Esc => {
                            self.autocomplete.dismiss();
                            return QuickCommandAction::None;
                        }
                        _ => {}
                    }
                }

                // Single Esc immediately closes QuickCommand (autocomplete dismissal was handled above)
                if key.code == KeyCode::Esc {
                    self.close();
                    return QuickCommandAction::Close;
                }

                match self.prompt_input.handle_key(key) {
                    ViAction::Submit => {
                        let text = self.prompt_input.text().trim().to_string();
                        if text.is_empty() {
                            self.error = Some("Type a calendar request first".to_string());
                            return QuickCommandAction::None;
                        }
                        let req_id = self.next_request_id;
                        self.next_request_id = self.next_request_id.wrapping_add(1);
                        self.error = None;
                        self.clarification = None;
                        self.autocomplete.clear();
                        self.phase = QuickCommandPhase::Thinking { request_id: req_id };
                        QuickCommandAction::SubmitPrompt {
                            request_id: req_id,
                            prompt_text: text,
                        }
                    }
                    ViAction::Escape => {
                        self.close();
                        QuickCommandAction::Close
                    }
                    _ => {
                        let line = self.prompt_input.text();
                        let col = self.prompt_input.cursor().1;
                        self.autocomplete
                            .update_for_at_mention(&line, col, contacts);
                        QuickCommandAction::None
                    }
                }
            }
            QuickCommandPhase::Preview => {
                let len = self.plan.as_ref().map_or(0, |p| p.items.len());
                if len > 0 {
                    self.selected_action_idx = self.selected_action_idx.min(len - 1);
                }
                match key.code {
                    KeyCode::Esc | KeyCode::Char('i') | KeyCode::Backspace => {
                        self.phase = QuickCommandPhase::Input;
                        self.prompt_input.set_mode(ViMode::Insert);
                        QuickCommandAction::None
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        if len > 0 {
                            self.selected_action_idx = (self.selected_action_idx + 1) % len;
                        }
                        QuickCommandAction::None
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        if len > 0 {
                            self.selected_action_idx = (self.selected_action_idx + len - 1) % len;
                        }
                        QuickCommandAction::None
                    }
                    KeyCode::Char(' ') => {
                        if let Some(ref mut p) = self.plan {
                            if let Some(item) = p.items.get_mut(self.selected_action_idx) {
                                item.checked = !item.checked;
                            }
                        }
                        QuickCommandAction::None
                    }
                    KeyCode::Char('e') if ctrl => {
                        let draft = self.plan.as_ref().and_then(|p| {
                            p.items
                                .get(self.selected_action_idx)
                                .and_then(|item| item.action.into_event_form_draft())
                        });
                        if let Some(d) = draft {
                            self.close();
                            QuickCommandAction::OpenInEventForm(Box::new(d))
                        } else {
                            self.error = Some(
                                "Ctrl-e only opens Add or Modify actions in EventForm".to_string(),
                            );
                            QuickCommandAction::None
                        }
                    }
                    KeyCode::Char('y') | KeyCode::Enter => self.emit_execute(true),
                    KeyCode::Char('s') => self.emit_execute(false),
                    _ => QuickCommandAction::None,
                }
            }
        }
    }

    fn emit_execute(&mut self, notify_guests: bool) -> QuickCommandAction {
        let actions: Vec<ResolvedNlAction> = self
            .plan
            .as_ref()
            .map(|p| {
                p.items
                    .iter()
                    .filter(|item| item.checked)
                    .map(|item| item.action.clone())
                    .collect()
            })
            .unwrap_or_default();
        if actions.is_empty() {
            self.error = Some("No actions checked — press Space to check an item".to_string());
            return QuickCommandAction::None;
        }
        self.close();
        QuickCommandAction::ExecutePlan {
            actions,
            notify_guests,
        }
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        selected_date: NaiveDate,
        selected_event: Option<&CalendarEvent>,
        spinner_tick: usize,
    ) -> Option<(u16, u16)> {
        if !self.open || area.width < 44 || area.height < 14 {
            return None;
        }
        let popup = centered_fixed_rect(
            88.min(area.width.saturating_sub(2)),
            22.min(area.height.saturating_sub(2)),
            area,
        );
        Clear.render(popup, buf);
        for y in popup.y..popup.y + popup.height {
            for x in popup.x..popup.x + popup.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(theme::modal_bg_style());
            }
        }

        let (title, border_color) = match self.phase {
            QuickCommandPhase::Input => (" ⚡ Quick Command [q] ", theme::MOCHA_MAUVE),
            QuickCommandPhase::Thinking { .. } => {
                (" ⚡ Quick Command — Planning… ", theme::MOCHA_TEAL)
            }
            QuickCommandPhase::Preview => (" ⚡ Quick Command — Plan Preview ", theme::MOCHA_GREEN),
        };

        let block = Block::default()
            .title(Span::styled(
                title,
                Style::default()
                    .fg(border_color)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color).bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let pad_x = inner.x + 1;
        let text_w = inner.width.saturating_sub(2);
        let footer_y = inner.y + inner.height - 1;
        let mut y = inner.y;
        let mut cursor_pos: Option<(u16, u16)> = None;

        // Context header
        let ctx_line = match selected_event {
            Some(ev) => format!(
                "Context: {} · Selected: '{}' ({})",
                selected_date.format("%a %b %-d, %Y"),
                truncate_display(&ev.summary, 32),
                ev.time_range_display()
            ),
            None => format!(
                "Context: {} · Selected: (none)",
                selected_date.format("%a %b %-d, %Y")
            ),
        };
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled(
                truncate_display(&ctx_line, usize::from(text_w)),
                theme::muted_style(),
            )),
            text_w,
        );
        y += 1;

        // Prompt line `> <input>`
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled(
                "> ",
                Style::default()
                    .fg(border_color)
                    .add_modifier(Modifier::BOLD),
            )),
            2,
        );
        let input_focused = self.phase == QuickCommandPhase::Input;
        if let Some(c) = self.prompt_input.render(
            Rect::new(pad_x + 2, y, text_w.saturating_sub(2), 1),
            buf,
            input_focused,
        ) {
            if input_focused {
                cursor_pos = Some(c);
            }
        }
        y += 1;

        // Horizontal divider
        for x in inner.x..inner.x + inner.width {
            buf[(x, y)]
                .set_symbol("─")
                .set_style(Style::default().fg(theme::MOCHA_SURFACE1));
        }
        y += 1;

        // Optional Error / Clarification banner
        if let Some(ref err) = self.error {
            if y < footer_y {
                buf.set_line(
                    pad_x,
                    y,
                    &Line::from(Span::styled(
                        truncate_display(&format!("{} {err}", icons::WARN), usize::from(text_w)),
                        Style::default()
                            .fg(theme::MOCHA_RED)
                            .add_modifier(Modifier::BOLD),
                    )),
                    text_w,
                );
                y += 1;
            }
        }
        if let Some(ref clar) = self.clarification {
            if y < footer_y {
                buf.set_line(
                    pad_x,
                    y,
                    &Line::from(Span::styled(
                        truncate_display(&format!("? Clarification: {clar}"), usize::from(text_w)),
                        Style::default()
                            .fg(theme::MOCHA_YELLOW)
                            .add_modifier(Modifier::BOLD),
                    )),
                    text_w,
                );
                y += 1;
            }
        }

        match self.phase {
            QuickCommandPhase::Input => {
                if self.autocomplete.is_visible() {
                    let drop_h = (self.autocomplete.suggestions.len() as u16)
                        .min(footer_y.saturating_sub(y));
                    for (i, c) in self
                        .autocomplete
                        .suggestions
                        .iter()
                        .take(usize::from(drop_h))
                        .enumerate()
                    {
                        let ry = y + i as u16;
                        let is_sel = i == self.autocomplete.selected;
                        let st = if is_sel {
                            Style::default()
                                .fg(theme::MOCHA_CRUST)
                                .bg(theme::MOCHA_MAUVE)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                                .fg(theme::MOCHA_TEXT)
                                .bg(theme::MOCHA_SURFACE0)
                        };
                        for x in pad_x..pad_x + text_w {
                            buf[(x, ry)].set_symbol(" ").set_style(st);
                        }
                        buf.set_line(
                            pad_x,
                            ry,
                            &Line::from(Span::styled(
                                truncate_display(
                                    &format!(" {} ", c.display_label()),
                                    usize::from(text_w),
                                ),
                                st,
                            )),
                            text_w,
                        );
                    }
                } else {
                    // 5 Example categories: Add, OOO, Modify, Delete, RSVP
                    let examples = [
                        ("Add", "Meet with @alice tomorrow 2pm for 45m with Meet"),
                        ("OOO", "Out of office Friday all day, decline new invites"),
                        ("Modify", "Push this meeting back by 1 hour and add @bob"),
                        ("Delete", "Cancel the Friday standup this week"),
                        (
                            "RSVP",
                            "Decline all future syncs with note 'schedule conflict'",
                        ),
                    ];
                    if y < footer_y {
                        buf.set_line(
                            pad_x,
                            y,
                            &Line::from(Span::styled("Examples:", theme::heading_style())),
                            text_w,
                        );
                        y += 1;
                    }
                    for (cat, ex) in examples {
                        if y >= footer_y {
                            break;
                        }
                        buf.set_line(
                            pad_x,
                            y,
                            &Line::from(vec![
                                Span::styled(
                                    format!("  {cat:<7} "),
                                    Style::default()
                                        .fg(theme::MOCHA_MAUVE)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    truncate_display(ex, usize::from(text_w).saturating_sub(10)),
                                    theme::subtext_style(),
                                ),
                            ]),
                            text_w,
                        );
                        y += 1;
                    }
                }

                buf.set_line(
                    pad_x,
                    footer_y,
                    &Line::from(vec![
                        Span::styled("Enter", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Plan  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("@", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Mention  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("Tab", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Complete  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Close", theme::key_label_style().bg(Color::Reset)),
                    ]),
                    text_w,
                );
            }
            QuickCommandPhase::Thinking { .. } => {
                let cy = y + footer_y.saturating_sub(y) / 2;
                buf.set_line(
                    pad_x,
                    cy,
                    &Line::from(Span::styled(
                        format!(
                            " {} Sending calendar context to agy…",
                            icons::spinner_frame(spinner_tick)
                        ),
                        Style::default()
                            .fg(theme::MOCHA_TEAL)
                            .add_modifier(Modifier::BOLD),
                    )),
                    text_w,
                );
                buf.set_line(
                    pad_x,
                    footer_y,
                    &Line::from(vec![
                        Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Cancel request", theme::key_label_style().bg(Color::Reset)),
                    ]),
                    text_w,
                );
            }
            QuickCommandPhase::Preview => {
                if let Some(ref plan) = self.plan {
                    if y < footer_y && !plan.summary.is_empty() {
                        buf.set_line(
                            pad_x,
                            y,
                            &Line::from(vec![
                                Span::styled(
                                    "Plan: ",
                                    Style::default()
                                        .fg(theme::MOCHA_GREEN)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    truncate_display(
                                        &plan.summary,
                                        usize::from(text_w).saturating_sub(6),
                                    ),
                                    theme::text_style(),
                                ),
                            ]),
                            text_w,
                        );
                        y += 1;
                    }
                    for w in &plan.warnings {
                        if y >= footer_y {
                            break;
                        }
                        buf.set_line(
                            pad_x,
                            y,
                            &Line::from(Span::styled(
                                truncate_display(
                                    &format!("{} {w}", icons::WARN),
                                    usize::from(text_w),
                                ),
                                theme::warning_style(),
                            )),
                            text_w,
                        );
                        y += 1;
                    }
                    y = y.saturating_add(1).min(footer_y);

                    for (idx, item) in plan.items.iter().enumerate() {
                        if y >= footer_y {
                            break;
                        }
                        let is_sel = idx == self.selected_action_idx;
                        let row_bg = if is_sel {
                            theme::MOCHA_SURFACE0
                        } else {
                            Color::Reset
                        };
                        if is_sel {
                            for x in pad_x..pad_x + text_w {
                                buf[(x, y)].set_bg(row_bg);
                            }
                        }

                        let badge_bg = match item.badge {
                            "ADD" => theme::MOCHA_GREEN,
                            "OOO" => theme::MOCHA_MAROON,
                            "EDIT" => theme::MOCHA_BLUE,
                            "DEL" => theme::MOCHA_RED,
                            "RSVP" => theme::MOCHA_YELLOW,
                            "LOC" => theme::MOCHA_TEAL,
                            _ => theme::MOCHA_MAUVE,
                        };
                        let chk = if item.checked { "[x]" } else { "[ ]" };
                        let marker = if is_sel { " ▶ " } else { "   " };
                        let head_style = if !item.checked {
                            Style::default()
                                .fg(theme::MOCHA_OVERLAY0)
                                .bg(row_bg)
                                .add_modifier(Modifier::CROSSED_OUT)
                        } else if is_sel {
                            Style::default()
                                .fg(theme::MOCHA_TEXT)
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(theme::MOCHA_TEXT).bg(row_bg)
                        };

                        let line = Line::from(vec![
                            Span::styled(
                                marker,
                                Style::default().fg(theme::MOCHA_GREEN).bg(row_bg),
                            ),
                            Span::styled(
                                format!("{chk} "),
                                Style::default().fg(theme::MOCHA_SUBTEXT1).bg(row_bg),
                            ),
                            Span::styled(
                                format!(" {} ", item.badge),
                                Style::default()
                                    .fg(theme::MOCHA_CRUST)
                                    .bg(badge_bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(" ", Style::default().bg(row_bg)),
                            Span::styled(
                                truncate_display(
                                    &item.headline,
                                    usize::from(text_w).saturating_sub(16),
                                ),
                                head_style,
                            ),
                        ]);
                        buf.set_line(pad_x, y, &line, text_w);
                        y += 1;

                        for det in item.details.iter().take(2) {
                            if y >= footer_y {
                                break;
                            }
                            buf.set_line(
                                pad_x + 7,
                                y,
                                &Line::from(Span::styled(
                                    truncate_display(det, usize::from(text_w).saturating_sub(8)),
                                    theme::subtext_style(),
                                )),
                                text_w.saturating_sub(7),
                            );
                            y += 1;
                        }
                    }
                }

                buf.set_line(
                    pad_x,
                    footer_y,
                    &Line::from(vec![
                        Span::styled("y/Enter", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Apply  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("s", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Silent  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("Space", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Toggle  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("Ctrl-e", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Edit Form  ", theme::key_label_style().bg(Color::Reset)),
                        Span::styled("Esc/i", theme::key_hint_style().bg(Color::Reset)),
                        Span::styled(" Edit Prompt", theme::key_label_style().bg(Color::Reset)),
                    ]),
                    text_w,
                );
            }
        }

        cursor_pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_command_single_esc_closes_from_insert_and_dismisses_autocomplete_first() {
        let contacts = vec![Contact {
            name: Some("Priya Patel".to_string()),
            email: "priya.patel@example.com".to_string(),
            frequency: 5,
            tier: crate::contacts::ContactRankTier::GoogleContacts,
        }];

        // 1. Single Esc in Input (ViMode::Insert) closes immediately
        let mut modal = QuickCommandModal::default();
        modal.open();
        assert!(modal.open);
        assert_eq!(modal.prompt_input.mode(), ViMode::Insert);
        let act = modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &contacts);
        assert!(matches!(act, QuickCommandAction::Close));
        assert!(!modal.open);

        // 2. When autocomplete dropdown is visible, first Esc dismisses autocomplete,
        //    and second Esc closes the modal
        modal.open();
        for ch in ['@', 'p', 'r'] {
            modal.handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &contacts,
            );
        }
        assert!(modal.autocomplete.is_visible());

        let act1 = modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &contacts);
        assert!(matches!(act1, QuickCommandAction::None));
        assert!(modal.open);
        assert!(!modal.autocomplete.is_visible());

        let act2 = modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &contacts);
        assert!(matches!(act2, QuickCommandAction::Close));
        assert!(!modal.open);
    }
}
