//! Wave 3 interactive modals: RecurringRsvp, EventForm, RecurringScope,
//! DeleteConfirm, MoveConfirm, and WorkLocation (with ViInput, ContactAutocomplete,
//! and DiscardModal guards).

use chrono::NaiveDate;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::{centered_fixed_rect, DiscardAction, DiscardModal};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};

use crate::config::icons;
use crate::contacts::{
    apply_at_mention_completion, apply_attendee_completion, Contact, ContactAutocomplete,
};
use crate::models::{
    summarize_rrule_short, CalendarEvent, EventFormDraft, OooDeclineMode, RecurrencePreset,
    RsvpScope, RsvpStatus, WorkLocationType,
};
use crate::move_slots::CandidateSlot;
use crate::ui::status_bar::truncate_display;

// ---------------------------------------------------------------------------
// 1. Recurring / Note RSVP Modal (`64×17/18`, BLUE border)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RecurringRsvpModal {
    pub open: bool,
    pub event_id: String,
    pub event_summary: String,
    pub schedule_line: String,
    pub is_recurring: bool,
    pub status: RsvpStatus,
    pub scope: RsvpScope,
    pub note_focused: bool,
    pub note_input: ViInput,
    pub autocomplete: ContactAutocomplete,
    pub discard_modal: DiscardModal,
}

impl Default for RecurringRsvpModal {
    fn default() -> Self {
        Self {
            open: false,
            event_id: String::new(),
            event_summary: String::new(),
            schedule_line: String::new(),
            is_recurring: false,
            status: RsvpStatus::Accepted,
            scope: RsvpScope::ThisInstance,
            note_focused: false,
            note_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Optional RSVP note (type @ to mention)"),
            autocomplete: ContactAutocomplete::default(),
            discard_modal: DiscardModal::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecurringRsvpAction {
    None,
    Close,
    Submit {
        event_id: String,
        status: RsvpStatus,
        scope: RsvpScope,
        note: Option<String>,
    },
}

impl RecurringRsvpModal {
    pub fn open_for(&mut self, ev: &CalendarEvent, initial_status: RsvpStatus) {
        self.open = true;
        self.event_id = ev.id.clone();
        self.event_summary = ev.summary.clone();
        let rec_badge = summarize_rrule_short(&ev.recurrence_rules)
            .map(|r| format!("  ·  {} {r}", icons::RECURRING))
            .unwrap_or_default();
        self.schedule_line = format!("{}{rec_badge}", ev.time_range_display());
        self.is_recurring = ev.is_recurring();
        self.status = initial_status;
        self.scope = RsvpScope::ThisInstance;
        self.note_focused = false;
        self.note_input.set_text("");
        self.note_input.set_mode(ViMode::Insert);
        self.autocomplete.clear();
        self.discard_modal.open = false;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.note_focused = false;
        self.autocomplete.clear();
        self.discard_modal.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent, contacts: &[Contact]) -> RecurringRsvpAction {
        if !self.open {
            return RecurringRsvpAction::None;
        }
        if self.discard_modal.open {
            match self.discard_modal.handle_key(key) {
                DiscardAction::Discard => {
                    self.close();
                    return RecurringRsvpAction::Close;
                }
                DiscardAction::Cancel | DiscardAction::None => return RecurringRsvpAction::None,
            }
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if self.note_focused {
            if self.autocomplete.is_visible() {
                match key.code {
                    KeyCode::Down => {
                        self.autocomplete.move_next();
                        return RecurringRsvpAction::None;
                    }
                    KeyCode::Up => {
                        self.autocomplete.move_prev();
                        return RecurringRsvpAction::None;
                    }
                    KeyCode::Char('n') if ctrl => {
                        self.autocomplete.move_next();
                        return RecurringRsvpAction::None;
                    }
                    KeyCode::Char('p') if ctrl => {
                        self.autocomplete.move_prev();
                        return RecurringRsvpAction::None;
                    }
                    KeyCode::Tab => {
                        if let Some(c) = self.autocomplete.selected_contact().cloned() {
                            let cur_text = self.note_input.text();
                            let col = self.note_input.cursor().1;
                            if let Some((new_line, new_col)) =
                                apply_at_mention_completion(&cur_text, col, &c.mention_handle())
                            {
                                self.note_input.set_text(&new_line);
                                self.note_input.set_cursor(0, new_col);
                                self.note_input.set_mode(ViMode::Insert);
                            }
                            self.autocomplete.clear();
                        }
                        return RecurringRsvpAction::None;
                    }
                    KeyCode::Esc => {
                        self.autocomplete.dismiss();
                        return RecurringRsvpAction::None;
                    }
                    _ => {}
                }
            }

            if key.code == KeyCode::Tab {
                self.note_focused = false;
                self.autocomplete.clear();
                return RecurringRsvpAction::None;
            }
            if key.code == KeyCode::Esc && self.note_input.mode() == ViMode::Normal {
                return self.request_close();
            }

            match self.note_input.handle_key(key) {
                ViAction::Submit => return self.build_submit(),
                ViAction::Escape => return self.request_close(),
                _ => {
                    let line = self.note_input.text();
                    let col = self.note_input.cursor().1;
                    self.autocomplete
                        .update_for_at_mention(&line, col, contacts);
                    return RecurringRsvpAction::None;
                }
            }
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.request_close(),
            KeyCode::Tab => {
                self.note_focused = true;
                self.note_input.set_mode(ViMode::Insert);
                RecurringRsvpAction::None
            }
            KeyCode::Char('y') => {
                self.status = RsvpStatus::Accepted;
                RecurringRsvpAction::None
            }
            KeyCode::Char('m') => {
                self.status = RsvpStatus::Tentative;
                RecurringRsvpAction::None
            }
            KeyCode::Char('n') => {
                self.status = RsvpStatus::Declined;
                RecurringRsvpAction::None
            }
            KeyCode::Char('t') if self.is_recurring => {
                self.scope = RsvpScope::ThisInstance;
                RecurringRsvpAction::None
            }
            KeyCode::Char('f') if self.is_recurring => {
                self.scope = RsvpScope::ThisAndFollowing;
                RecurringRsvpAction::None
            }
            KeyCode::Char('a') if self.is_recurring => {
                self.scope = RsvpScope::AllEvents;
                RecurringRsvpAction::None
            }
            KeyCode::Char('j') | KeyCode::Down if self.is_recurring => {
                self.scope = match self.scope {
                    RsvpScope::ThisInstance => RsvpScope::ThisAndFollowing,
                    RsvpScope::ThisAndFollowing => RsvpScope::AllEvents,
                    RsvpScope::AllEvents => RsvpScope::ThisInstance,
                };
                RecurringRsvpAction::None
            }
            KeyCode::Char('k') | KeyCode::Up if self.is_recurring => {
                self.scope = match self.scope {
                    RsvpScope::ThisInstance => RsvpScope::AllEvents,
                    RsvpScope::ThisAndFollowing => RsvpScope::ThisInstance,
                    RsvpScope::AllEvents => RsvpScope::ThisAndFollowing,
                };
                RecurringRsvpAction::None
            }
            KeyCode::Enter => self.build_submit(),
            _ => RecurringRsvpAction::None,
        }
    }

    fn request_close(&mut self) -> RecurringRsvpAction {
        if !self.note_input.text().trim().is_empty() {
            self.discard_modal.open = true;
            self.discard_modal.message = "Discard RSVP note?".to_string();
            self.discard_modal.selected = 0;
            RecurringRsvpAction::None
        } else {
            self.close();
            RecurringRsvpAction::Close
        }
    }

    fn build_submit(&mut self) -> RecurringRsvpAction {
        let note = {
            let trimmed = self.note_input.text().trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        let action = RecurringRsvpAction::Submit {
            event_id: self.event_id.clone(),
            status: self.status,
            scope: if self.is_recurring {
                self.scope
            } else {
                RsvpScope::ThisInstance
            },
            note,
        };
        self.close();
        action
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 32 || area.height < 12 {
            return None;
        }
        let h = if self.is_recurring { 18 } else { 15 };
        let popup = centered_fixed_rect(
            64.min(area.width.saturating_sub(2)),
            h.min(area.height.saturating_sub(2)),
            area,
        );
        Clear.render(popup, buf);
        fill_modal_bg(popup, buf);

        let block = Block::default()
            .title(Span::styled(
                if self.is_recurring {
                    " RSVP to Recurring Event "
                } else {
                    " RSVP with Note "
                },
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let mut y = inner.y;
        let pad_x = inner.x + 1;
        let text_w = inner.width.saturating_sub(2);

        // Event summary & schedule
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled(
                truncate_display(&self.event_summary, usize::from(text_w)),
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .add_modifier(Modifier::BOLD),
            )),
            text_w,
        );
        y += 1;
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled(
                truncate_display(&self.schedule_line, usize::from(text_w)),
                theme::subtext_style(),
            )),
            text_w,
        );
        y += 2;

        // Interactive RSVP pills
        let pill = |st: RsvpStatus, label: &str, col: Color| -> Span<'static> {
            if self.status == st {
                Span::styled(
                    format!(" {label} "),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(col)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled(format!(" {label} "), theme::subtext_style())
            }
        };
        buf.set_line(
            pad_x,
            y,
            &Line::from(vec![
                Span::styled("Response: ", theme::muted_style()),
                pill(RsvpStatus::Accepted, "(y) Yes", theme::MOCHA_GREEN),
                Span::raw("  "),
                pill(RsvpStatus::Tentative, "(m) Maybe", theme::MOCHA_PEACH),
                Span::raw("  "),
                pill(RsvpStatus::Declined, "(n) No", theme::MOCHA_RED),
            ]),
            text_w,
        );
        y += 2;

        // Scope radio buttons (when recurring)
        if self.is_recurring {
            buf.set_line(
                pad_x,
                y,
                &Line::from(Span::styled("Apply to:", theme::muted_style())),
                text_w,
            );
            y += 1;
            let scopes = [
                (RsvpScope::ThisInstance, "[t] This event"),
                (RsvpScope::ThisAndFollowing, "[f] This and following events"),
                (RsvpScope::AllEvents, "[a] All events in the series"),
            ];
            for (sc, label) in scopes {
                let active = self.scope == sc;
                let radio = if active { "●" } else { "○" };
                let style = if active && !self.note_focused {
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD)
                } else if active {
                    Style::default().fg(theme::MOCHA_TEXT)
                } else {
                    theme::subtext_style()
                };
                buf.set_line(
                    pad_x + 1,
                    y,
                    &Line::from(Span::styled(format!("{radio} {label}"), style)),
                    text_w.saturating_sub(1),
                );
                y += 1;
            }
            y += 1;
        }

        // Note field
        let note_label_style = if self.note_focused {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::muted_style()
        };
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled("Note (Tab):", note_label_style)),
            text_w,
        );
        y += 1;

        let input_rect = Rect::new(pad_x, y, text_w, 1);
        let cursor = self.note_input.render(input_rect, buf, self.note_focused);
        y += 1;

        // Autocomplete popup if active
        if self.note_focused && self.autocomplete.is_visible() {
            render_autocomplete_dropdown(
                Rect::new(pad_x, y, text_w, inner.y + inner.height - 1 - y),
                buf,
                &self.autocomplete,
            );
        }

        // Footer hints
        let fy = inner.y + inner.height - 1;
        buf.set_line(
            pad_x,
            fy,
            &Line::from(vec![
                Span::styled("Enter", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Send  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Tab", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Note  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("y/m/n", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Status  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
            ]),
            text_w,
        );

        if self.discard_modal.open {
            self.discard_modal.render(area, buf);
            return None;
        }
        if self.note_focused {
            cursor
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Event Authoring / Editing Modal (`a` / `A` / `X` / `e` / `Ctrl-v` $EDITOR)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EventFormModal {
    pub open: bool,
    pub draft: EventFormDraft,
    pub focused_field: usize,
    pub by_days_cursor: usize,
    pub title_input: ViInput,
    pub date_input: ViInput,
    pub end_date_input: ViInput,
    pub start_time_input: ViInput,
    pub end_time_input: ViInput,
    pub custom_rrule_input: ViInput,
    pub attendees_input: ViInput,
    pub location_input: ViInput,
    pub description_input: ViInput,
    pub decline_msg_input: ViInput,
    pub autocomplete: ContactAutocomplete,
    pub discard_modal: DiscardModal,
    pub error: Option<String>,
}

impl Default for EventFormModal {
    fn default() -> Self {
        let today = crate::models::now_local().date_naive();
        Self::from_draft(EventFormDraft::new_for_date(today, false), false)
    }
}

#[derive(Debug, Clone)]
pub enum EventFormAction {
    None,
    Close,
    Submit(Box<EventFormDraft>),
    OpenInEditor(Box<EventFormDraft>),
}

const DAY_SHORT: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];

impl EventFormModal {
    fn from_draft(draft: EventFormDraft, open: bool) -> Self {
        let mut m = Self {
            open,
            draft,
            focused_field: 1,
            by_days_cursor: 0,
            title_input: ViInput::new(false, ViMode::Insert).with_placeholder("Event title"),
            date_input: ViInput::new(false, ViMode::Insert).with_placeholder("YYYY-MM-DD"),
            end_date_input: ViInput::new(false, ViMode::Insert).with_placeholder("YYYY-MM-DD"),
            start_time_input: ViInput::new(false, ViMode::Insert).with_placeholder("HH:MM"),
            end_time_input: ViInput::new(false, ViMode::Insert).with_placeholder("HH:MM or 24:00"),
            custom_rrule_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("RRULE:FREQ=WEEKLY;INTERVAL=2"),
            attendees_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("alice@example.com, bob@example.com"),
            location_input: ViInput::new(false, ViMode::Insert).with_placeholder("Room or address"),
            description_input: ViInput::new(true, ViMode::Insert)
                .with_placeholder("Notes / agenda (type @ to mention)"),
            decline_msg_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Auto-decline message"),
            autocomplete: ContactAutocomplete::default(),
            discard_modal: DiscardModal::default(),
            error: None,
        };
        m.sync_inputs_from_draft();
        m
    }

    pub fn open_with_draft(&mut self, draft: EventFormDraft) {
        *self = Self::from_draft(draft, true);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.error = None;
        self.autocomplete.clear();
        self.discard_modal.open = false;
    }

    pub fn sync_inputs_from_draft(&mut self) {
        self.title_input.set_text(&self.draft.title);
        self.title_input.set_mode(ViMode::Insert);
        self.date_input.set_text(&self.draft.date_str);
        self.date_input.set_mode(ViMode::Insert);
        self.end_date_input.set_text(&self.draft.end_date_str);
        self.end_date_input.set_mode(ViMode::Insert);
        self.start_time_input.set_text(&self.draft.start_time_str);
        self.start_time_input.set_mode(ViMode::Insert);
        self.end_time_input.set_text(&self.draft.end_time_str);
        self.end_time_input.set_mode(ViMode::Insert);
        self.custom_rrule_input.set_text(&self.draft.custom_rrule);
        self.custom_rrule_input.set_mode(ViMode::Insert);
        self.attendees_input.set_text(&self.draft.attendees_str);
        self.attendees_input.set_mode(ViMode::Insert);
        self.location_input.set_text(&self.draft.location);
        self.location_input.set_mode(ViMode::Insert);
        self.description_input.set_text(&self.draft.description);
        self.description_input.set_mode(ViMode::Insert);
        self.decline_msg_input
            .set_text(&self.draft.ooo_decline_message);
        self.decline_msg_input.set_mode(ViMode::Insert);
    }

    pub fn sync_draft_from_inputs(&mut self) {
        self.draft.title = self.title_input.text();
        self.draft.date_str = self.date_input.text();
        self.draft.end_date_str = if self.draft.is_ooo {
            self.end_date_input.text()
        } else {
            self.date_input.text()
        };
        self.draft.start_time_str = self.start_time_input.text();
        self.draft.end_time_str = self.end_time_input.text();
        self.draft.custom_rrule = self.custom_rrule_input.text();
        self.draft.attendees_str = self.attendees_input.text();
        self.draft.location = self.location_input.text();
        self.draft.description = self.description_input.text();
        self.draft.ooo_decline_message = self.decline_msg_input.text();
    }

    fn max_field_idx(&self) -> usize {
        if self.draft.is_ooo {
            8
        } else {
            9
        }
    }

    fn has_field_6(&self) -> bool {
        !self.draft.is_ooo
            && matches!(
                self.draft.recurrence_preset,
                RecurrencePreset::Weekly | RecurrencePreset::Biweekly | RecurrencePreset::Custom(_)
            )
    }

    fn advance_field(&mut self, forward: bool) {
        let max_idx = self.max_field_idx();
        let mut next = if forward {
            (self.focused_field + 1) % (max_idx + 1)
        } else {
            (self.focused_field + max_idx) % (max_idx + 1)
        };
        if !self.draft.is_ooo && next == 6 && !self.has_field_6() {
            next = if forward { 7 } else { 5 };
        }
        self.focused_field = next;
        self.autocomplete.clear();
    }

    pub fn handle_paste(&mut self, text: &str) {
        if !self.open {
            return;
        }
        if let Some(inp) = self.active_text_input_mut() {
            inp.insert_str(text);
        }
        self.sync_draft_from_inputs();
    }

    fn active_text_input_mut(&mut self) -> Option<&mut ViInput> {
        if self.draft.is_ooo {
            match self.focused_field {
                1 => Some(&mut self.title_input),
                2 => Some(&mut self.date_input),
                3 => Some(&mut self.end_date_input),
                4 => Some(&mut self.start_time_input),
                5 => Some(&mut self.end_time_input),
                8 => Some(&mut self.decline_msg_input),
                _ => None,
            }
        } else {
            match self.focused_field {
                1 => Some(&mut self.title_input),
                2 => Some(&mut self.date_input),
                3 => Some(&mut self.start_time_input),
                4 => Some(&mut self.end_time_input),
                6 if matches!(self.draft.recurrence_preset, RecurrencePreset::Custom(_)) => {
                    Some(&mut self.custom_rrule_input)
                }
                7 => Some(&mut self.attendees_input),
                8 => Some(&mut self.location_input),
                9 => Some(&mut self.description_input),
                _ => None,
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, contacts: &[Contact]) -> EventFormAction {
        if !self.open {
            return EventFormAction::None;
        }
        if self.discard_modal.open {
            match self.discard_modal.handle_key(key) {
                DiscardAction::Discard => {
                    self.close();
                    return EventFormAction::Close;
                }
                DiscardAction::Cancel | DiscardAction::None => return EventFormAction::None,
            }
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        self.error = None;

        // Global shortcuts inside EventForm
        if ctrl && key.code == KeyCode::Char('s') {
            return self.try_submit();
        }
        if ctrl && key.code == KeyCode::Char('o') {
            self.sync_draft_from_inputs();
            self.draft.toggle_ooo();
            self.sync_inputs_from_draft();
            self.focused_field = self.focused_field.min(self.max_field_idx());
            return EventFormAction::None;
        }
        if ctrl && key.code == KeyCode::Char('g') && !self.draft.is_ooo {
            self.draft.attach_gvc = !self.draft.attach_gvc;
            return EventFormAction::None;
        }
        if ctrl && key.code == KeyCode::Char('v') {
            self.sync_draft_from_inputs();
            return EventFormAction::OpenInEditor(Box::new(self.draft.clone()));
        }

        // Autocomplete handling for Attendees (field 7), Notes (field 9), or OOO decline msg (field 8)
        let is_attendees_field = !self.draft.is_ooo && self.focused_field == 7;
        let is_at_mention_field = (!self.draft.is_ooo && self.focused_field == 9)
            || (self.draft.is_ooo && self.focused_field == 8);

        if (is_attendees_field || is_at_mention_field) && self.autocomplete.is_visible() {
            match key.code {
                KeyCode::Down => {
                    self.autocomplete.move_next();
                    return EventFormAction::None;
                }
                KeyCode::Up => {
                    self.autocomplete.move_prev();
                    return EventFormAction::None;
                }
                KeyCode::Char('n') if ctrl => {
                    self.autocomplete.move_next();
                    return EventFormAction::None;
                }
                KeyCode::Char('p') if ctrl => {
                    self.autocomplete.move_prev();
                    return EventFormAction::None;
                }
                KeyCode::Tab => {
                    if let Some(c) = self.autocomplete.selected_contact().cloned() {
                        if is_attendees_field {
                            let updated =
                                apply_attendee_completion(&self.attendees_input.text(), &c.email);
                            let len = updated.chars().count();
                            self.attendees_input.set_text(&updated);
                            self.attendees_input.set_cursor(0, len);
                            self.attendees_input.set_mode(ViMode::Insert);
                        } else if let Some(inp) = self.active_text_input_mut() {
                            let (row, col) = inp.cursor();
                            let lines: Vec<String> = inp.lines().to_vec();
                            if let Some(cur_line) = lines.get(row) {
                                if let Some((new_line, new_col)) =
                                    apply_at_mention_completion(cur_line, col, &c.mention_handle())
                                {
                                    let mut new_lines = lines;
                                    new_lines[row] = new_line;
                                    inp.set_text(&new_lines.join("\n"));
                                    inp.set_cursor(row, new_col);
                                    inp.set_mode(ViMode::Insert);
                                }
                            }
                        }
                        self.autocomplete.clear();
                        self.sync_draft_from_inputs();
                    }
                    return EventFormAction::None;
                }
                KeyCode::Esc => {
                    self.autocomplete.dismiss();
                    return EventFormAction::None;
                }
                _ => {}
            }
        }

        // Field navigation via Tab / BackTab
        if key.code == KeyCode::Tab {
            self.advance_field(true);
            return EventFormAction::None;
        }
        if key.code == KeyCode::BackTab {
            self.advance_field(false);
            return EventFormAction::None;
        }

        // Non-text selector fields
        if self.focused_field == 0 {
            match key.code {
                KeyCode::Esc => return self.request_close(),
                KeyCode::Char('e') => {
                    if self.draft.is_ooo {
                        self.sync_draft_from_inputs();
                        self.draft.toggle_ooo();
                        self.sync_inputs_from_draft();
                    }
                }
                KeyCode::Char('o') => {
                    if !self.draft.is_ooo {
                        self.sync_draft_from_inputs();
                        self.draft.toggle_ooo();
                        self.sync_inputs_from_draft();
                    }
                }
                KeyCode::Char('h')
                | KeyCode::Char('l')
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Char(' ') => {
                    self.sync_draft_from_inputs();
                    self.draft.toggle_ooo();
                    self.sync_inputs_from_draft();
                }
                KeyCode::Enter => return self.try_submit(),
                KeyCode::Char('j') | KeyCode::Down => self.advance_field(true),
                KeyCode::Char('k') | KeyCode::Up => self.advance_field(false),
                _ => {}
            }
            return EventFormAction::None;
        }

        if !self.draft.is_ooo && self.focused_field == 5 {
            match key.code {
                KeyCode::Esc => return self.request_close(),
                KeyCode::Char('l') | KeyCode::Right | KeyCode::Char(' ') => {
                    self.cycle_recurrence(true);
                }
                KeyCode::Char('h') | KeyCode::Left => {
                    self.cycle_recurrence(false);
                }
                KeyCode::Enter => return self.try_submit(),
                KeyCode::Char('j') | KeyCode::Down => self.advance_field(true),
                KeyCode::Char('k') | KeyCode::Up => self.advance_field(false),
                _ => {}
            }
            return EventFormAction::None;
        }

        if !self.draft.is_ooo
            && self.focused_field == 6
            && matches!(
                self.draft.recurrence_preset,
                RecurrencePreset::Weekly | RecurrencePreset::Biweekly
            )
        {
            match key.code {
                KeyCode::Esc => return self.request_close(),
                KeyCode::Char('l') | KeyCode::Right => {
                    self.by_days_cursor = (self.by_days_cursor + 1) % 7;
                }
                KeyCode::Char('h') | KeyCode::Left => {
                    self.by_days_cursor = (self.by_days_cursor + 6) % 7;
                }
                KeyCode::Char(' ') => {
                    self.draft.by_days[self.by_days_cursor] =
                        !self.draft.by_days[self.by_days_cursor];
                }
                KeyCode::Enter => return self.try_submit(),
                KeyCode::Char('j') | KeyCode::Down => self.advance_field(true),
                KeyCode::Char('k') | KeyCode::Up => self.advance_field(false),
                _ => {}
            }
            return EventFormAction::None;
        }

        if self.draft.is_ooo && self.focused_field == 6 {
            match key.code {
                KeyCode::Esc => return self.request_close(),
                KeyCode::Char('h')
                | KeyCode::Char('l')
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Char(' ') => {
                    self.draft.ooo_auto_decline = !self.draft.ooo_auto_decline;
                }
                KeyCode::Char('y') => self.draft.ooo_auto_decline = true,
                KeyCode::Char('n') => self.draft.ooo_auto_decline = false,
                KeyCode::Char('a') => {
                    self.draft.ooo_auto_decline = true;
                    self.draft.ooo_decline_mode = OooDeclineMode::NewAndExisting;
                }
                KeyCode::Char('o') => {
                    self.draft.ooo_auto_decline = true;
                    self.draft.ooo_decline_mode = OooDeclineMode::OnlyNew;
                }
                KeyCode::Enter => return self.try_submit(),
                KeyCode::Char('j') | KeyCode::Down => self.advance_field(true),
                KeyCode::Char('k') | KeyCode::Up => self.advance_field(false),
                _ => {}
            }
            return EventFormAction::None;
        }

        if self.draft.is_ooo && self.focused_field == 7 {
            match key.code {
                KeyCode::Esc => return self.request_close(),
                KeyCode::Char('a') => {
                    self.draft.ooo_decline_mode = OooDeclineMode::NewAndExisting;
                }
                KeyCode::Char('o') => {
                    self.draft.ooo_decline_mode = OooDeclineMode::OnlyNew;
                }
                KeyCode::Char('h')
                | KeyCode::Char('l')
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Char(' ') => {
                    self.draft.ooo_decline_mode = match self.draft.ooo_decline_mode {
                        OooDeclineMode::NewAndExisting => OooDeclineMode::OnlyNew,
                        _ => OooDeclineMode::NewAndExisting,
                    };
                }
                KeyCode::Enter => return self.try_submit(),
                KeyCode::Char('j') | KeyCode::Down => self.advance_field(true),
                KeyCode::Char('k') | KeyCode::Up => self.advance_field(false),
                _ => {}
            }
            return EventFormAction::None;
        }

        // Text input fields via ViInput
        let is_multiline = !self.draft.is_ooo && self.focused_field == 9;
        if let Some(inp) = self.active_text_input_mut() {
            if is_multiline && key.code == KeyCode::Enter && inp.mode() == ViMode::Normal {
                return self.try_submit();
            }
            if !is_multiline && key.code == KeyCode::Down && inp.mode() == ViMode::Normal {
                self.advance_field(true);
                return EventFormAction::None;
            }
            if !is_multiline && key.code == KeyCode::Up && inp.mode() == ViMode::Normal {
                self.advance_field(false);
                return EventFormAction::None;
            }

            let act = inp.handle_key(key);
            self.sync_draft_from_inputs();
            match act {
                ViAction::Submit => return self.try_submit(),
                ViAction::Escape => return self.request_close(),
                _ => {
                    if is_attendees_field {
                        self.autocomplete
                            .update_for_attendees(&self.attendees_input.text(), contacts);
                    } else if is_at_mention_field {
                        let (row, col) = if !self.draft.is_ooo {
                            self.description_input.cursor()
                        } else {
                            self.decline_msg_input.cursor()
                        };
                        let line = if !self.draft.is_ooo {
                            self.description_input
                                .lines()
                                .get(row)
                                .cloned()
                                .unwrap_or_default()
                        } else {
                            self.decline_msg_input.text()
                        };
                        self.autocomplete
                            .update_for_at_mention(&line, col, contacts);
                    }
                }
            }
        }

        EventFormAction::None
    }

    fn cycle_recurrence(&mut self, forward: bool) {
        let next = if forward {
            match self.draft.recurrence_preset {
                RecurrencePreset::None => RecurrencePreset::Daily,
                RecurrencePreset::Daily => RecurrencePreset::EveryWeekday,
                RecurrencePreset::EveryWeekday => RecurrencePreset::Weekly,
                RecurrencePreset::Weekly => RecurrencePreset::Biweekly,
                RecurrencePreset::Biweekly => RecurrencePreset::Monthly,
                RecurrencePreset::Monthly => {
                    RecurrencePreset::Custom(self.draft.custom_rrule.clone())
                }
                RecurrencePreset::Custom(_) => RecurrencePreset::None,
            }
        } else {
            match self.draft.recurrence_preset {
                RecurrencePreset::None => RecurrencePreset::Custom(self.draft.custom_rrule.clone()),
                RecurrencePreset::Daily => RecurrencePreset::None,
                RecurrencePreset::EveryWeekday => RecurrencePreset::Daily,
                RecurrencePreset::Weekly => RecurrencePreset::EveryWeekday,
                RecurrencePreset::Biweekly => RecurrencePreset::Weekly,
                RecurrencePreset::Monthly => RecurrencePreset::Biweekly,
                RecurrencePreset::Custom(_) => RecurrencePreset::Monthly,
            }
        };
        self.draft.recurrence_preset = next;
    }

    fn request_close(&mut self) -> EventFormAction {
        self.sync_draft_from_inputs();
        if self.draft.is_dirty() {
            self.discard_modal.open = true;
            self.discard_modal.message = "Discard unsaved event changes?".to_string();
            self.discard_modal.selected = 0;
            EventFormAction::None
        } else {
            self.close();
            EventFormAction::Close
        }
    }

    fn try_submit(&mut self) -> EventFormAction {
        self.sync_draft_from_inputs();
        let tz = crate::models::active_tz();
        if let Err(err) = self.draft.to_local_rfc3339_pair(tz) {
            self.error = Some(format!("{err}"));
            return EventFormAction::None;
        }
        let draft = self.draft.clone();
        self.close();
        EventFormAction::Submit(Box::new(draft))
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 44 || area.height < 16 {
            return None;
        }
        let desired_h: u16 = if self.draft.is_ooo { 19 } else { 24 };
        let popup = centered_fixed_rect(
            76.min(area.width.saturating_sub(2)),
            desired_h.min(area.height.saturating_sub(2)),
            area,
        );
        Clear.render(popup, buf);
        fill_modal_bg(popup, buf);

        let border_color = if self.draft.is_ooo {
            theme::MOCHA_MAROON
        } else {
            theme::MOCHA_BLUE
        };
        let title = match (self.draft.editing_event_id.is_some(), self.draft.is_ooo) {
            (true, true) => " Edit Out of Office ",
            (true, false) => {
                if self.draft.edit_master_series {
                    " Edit Recurring Series "
                } else {
                    " Edit Event "
                }
            }
            (false, true) => " New Out of Office ",
            (false, false) => " New Event ",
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
        let label_w: u16 = 13;
        let field_x = pad_x + label_w;
        let field_w = text_w.saturating_sub(label_w);
        let footer_y = inner.y + inner.height - 1;
        let mut y = inner.y;
        let mut cursor_pos: Option<(u16, u16)> = None;

        // Field 0: Type pills
        let f0 = self.focused_field == 0;
        let ev_pill = if !self.draft.is_ooo {
            Span::styled(
                format!(" {} [e] Event ", icons::CALENDAR),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                format!(" {} [e] Event ", icons::CALENDAR),
                theme::dim_style(),
            )
        };
        let ooo_pill = if self.draft.is_ooo {
            Span::styled(
                format!(" {} [o] Out of Office ", icons::OOO),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_MAROON)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                format!(" {} [o] Out of Office ", icons::OOO),
                theme::dim_style(),
            )
        };
        render_field_label(buf, pad_x, y, "Type", f0, border_color);
        buf.set_line(
            field_x,
            y,
            &Line::from(vec![
                ev_pill,
                Span::raw("  "),
                ooo_pill,
                Span::styled("  (Ctrl-o)", theme::dim_style()),
            ]),
            field_w,
        );
        y += 2;

        // Field 1: Title
        render_field_label(
            buf,
            pad_x,
            y,
            "Title",
            self.focused_field == 1,
            border_color,
        );
        if let Some(c) = self.title_input.render(
            Rect::new(field_x, y, field_w, 1),
            buf,
            self.focused_field == 1,
        ) {
            if self.focused_field == 1 {
                cursor_pos = Some(c);
            }
        }
        y += 1;

        if self.draft.is_ooo {
            // OOO Fields 2..=8
            render_field_label(
                buf,
                pad_x,
                y,
                "Start Date",
                self.focused_field == 2,
                border_color,
            );
            if let Some(c) = self.date_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 2,
            ) {
                if self.focused_field == 2 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            render_field_label(
                buf,
                pad_x,
                y,
                "End Date",
                self.focused_field == 3,
                border_color,
            );
            if let Some(c) = self.end_date_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 3,
            ) {
                if self.focused_field == 3 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            render_field_label(
                buf,
                pad_x,
                y,
                "Start Time",
                self.focused_field == 4,
                border_color,
            );
            if let Some(c) = self.start_time_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 4,
            ) {
                if self.focused_field == 4 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            render_field_label(
                buf,
                pad_x,
                y,
                "End Time",
                self.focused_field == 5,
                border_color,
            );
            if let Some(c) = self.end_time_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 5,
            ) {
                if self.focused_field == 5 {
                    cursor_pos = Some(c);
                }
            }
            y += 2;

            // Field 6: Auto-decline checkbox
            render_field_label(
                buf,
                pad_x,
                y,
                "Decline",
                self.focused_field == 6,
                border_color,
            );
            let chk = if self.draft.ooo_auto_decline {
                "[x]"
            } else {
                "[ ]"
            };
            let chk_style = if self.focused_field == 6 {
                Style::default()
                    .fg(theme::MOCHA_MAROON)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::text_style()
            };
            buf.set_line(
                field_x,
                y,
                &Line::from(Span::styled(
                    format!("{chk} Automatically decline meetings"),
                    chk_style,
                )),
                field_w,
            );
            y += 1;

            // Field 7: Scope
            render_field_label(
                buf,
                pad_x,
                y,
                "Scope",
                self.focused_field == 7,
                border_color,
            );
            let a_sel = self.draft.ooo_decline_mode == OooDeclineMode::NewAndExisting;
            let o_sel = self.draft.ooo_decline_mode == OooDeclineMode::OnlyNew;
            buf.set_line(
                field_x,
                y,
                &Line::from(vec![
                    Span::styled(
                        " [a] New and existing ",
                        if a_sel {
                            Style::default()
                                .fg(theme::MOCHA_CRUST)
                                .bg(theme::MOCHA_MAROON)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            theme::subtext_style()
                        },
                    ),
                    Span::raw("  "),
                    Span::styled(
                        " [o] Only new ",
                        if o_sel {
                            Style::default()
                                .fg(theme::MOCHA_CRUST)
                                .bg(theme::MOCHA_MAROON)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            theme::subtext_style()
                        },
                    ),
                ]),
                field_w,
            );
            y += 2;

            // Field 8: Decline message
            render_field_label(
                buf,
                pad_x,
                y,
                "Message",
                self.focused_field == 8,
                border_color,
            );
            if let Some(c) = self.decline_msg_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 8,
            ) {
                if self.focused_field == 8 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;
        } else {
            // Standard Fields 2..=9
            render_field_label(buf, pad_x, y, "Date", self.focused_field == 2, border_color);
            if let Some(c) = self.date_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 2,
            ) {
                if self.focused_field == 2 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            render_field_label(
                buf,
                pad_x,
                y,
                "Start",
                self.focused_field == 3,
                border_color,
            );
            if let Some(c) = self.start_time_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 3,
            ) {
                if self.focused_field == 3 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            render_field_label(buf, pad_x, y, "End", self.focused_field == 4, border_color);
            if let Some(c) = self.end_time_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 4,
            ) {
                if self.focused_field == 4 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            // Field 5: Repeat preset selector
            render_field_label(
                buf,
                pad_x,
                y,
                "Repeat",
                self.focused_field == 5,
                border_color,
            );
            let preset_label = match self.draft.recurrence_preset {
                RecurrencePreset::None => "Does not repeat",
                RecurrencePreset::Daily => "Daily",
                RecurrencePreset::EveryWeekday => "Every weekday (Mon–Fri)",
                RecurrencePreset::Weekly => "Weekly",
                RecurrencePreset::Biweekly => "Biweekly (every 2 weeks)",
                RecurrencePreset::Monthly => "Monthly",
                RecurrencePreset::Custom(_) => "Custom RRULE",
            };
            buf.set_line(
                field_x,
                y,
                &Line::from(vec![
                    Span::styled("◀ ", theme::muted_style()),
                    Span::styled(
                        preset_label,
                        if self.focused_field == 5 {
                            Style::default()
                                .fg(theme::MOCHA_BLUE)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            theme::text_style()
                        },
                    ),
                    Span::styled(" ▶  (h/l)", theme::dim_style()),
                ]),
                field_w,
            );
            y += 1;

            // Field 6: By Days or Custom RRULE
            if matches!(
                self.draft.recurrence_preset,
                RecurrencePreset::Weekly | RecurrencePreset::Biweekly
            ) {
                render_field_label(
                    buf,
                    pad_x,
                    y,
                    "By Days",
                    self.focused_field == 6,
                    border_color,
                );
                let mut day_spans = Vec::new();
                for (i, code) in DAY_SHORT.iter().enumerate() {
                    let on = self.draft.by_days[i];
                    let is_cur = self.focused_field == 6 && self.by_days_cursor == i;
                    let st = if is_cur {
                        Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(theme::MOCHA_PEACH)
                            .add_modifier(Modifier::BOLD)
                    } else if on {
                        Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(theme::MOCHA_BLUE)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        theme::dim_style()
                    };
                    day_spans.push(Span::styled(format!("[{code}]"), st));
                    day_spans.push(Span::raw(" "));
                }
                buf.set_line(field_x, y, &Line::from(day_spans), field_w);
                y += 1;
            } else if matches!(self.draft.recurrence_preset, RecurrencePreset::Custom(_)) {
                render_field_label(
                    buf,
                    pad_x,
                    y,
                    "RRULE",
                    self.focused_field == 6,
                    border_color,
                );
                if let Some(c) = self.custom_rrule_input.render(
                    Rect::new(field_x, y, field_w, 1),
                    buf,
                    self.focused_field == 6,
                ) {
                    if self.focused_field == 6 {
                        cursor_pos = Some(c);
                    }
                }
                y += 1;
            }

            // Generated RRULE preview
            if let Some(rrule) = self.draft.effective_rrule() {
                buf.set_line(
                    field_x,
                    y,
                    &Line::from(Span::styled(
                        format!("Generated: {rrule}"),
                        Style::default().fg(theme::MOCHA_MAUVE),
                    )),
                    field_w,
                );
                y += 1;
            }

            // Field 7: Attendees
            render_field_label(
                buf,
                pad_x,
                y,
                "Attendees",
                self.focused_field == 7,
                border_color,
            );
            if let Some(c) = self.attendees_input.render(
                Rect::new(field_x, y, field_w, 1),
                buf,
                self.focused_field == 7,
            ) {
                if self.focused_field == 7 {
                    cursor_pos = Some(c);
                }
            }
            y += 1;

            // Field 8: Location + Meet toggle
            render_field_label(
                buf,
                pad_x,
                y,
                "Location",
                self.focused_field == 8,
                border_color,
            );
            let meet_badge = if self.draft.attach_gvc {
                format!(" {} Meet: ON (Ctrl-g)", icons::MEET)
            } else {
                format!(" {} Meet: OFF (Ctrl-g)", icons::MEET)
            };
            let meet_w = 22u16.min(field_w / 2);
            let loc_w = field_w.saturating_sub(meet_w);
            if let Some(c) = self.location_input.render(
                Rect::new(field_x, y, loc_w, 1),
                buf,
                self.focused_field == 8,
            ) {
                if self.focused_field == 8 {
                    cursor_pos = Some(c);
                }
            }
            buf.set_line(
                field_x + loc_w,
                y,
                &Line::from(Span::styled(
                    meet_badge,
                    Style::default().fg(if self.draft.attach_gvc {
                        theme::MOCHA_GREEN
                    } else {
                        theme::MOCHA_OVERLAY0
                    }),
                )),
                meet_w,
            );
            y += 1;

            // Field 9: Notes (multiline)
            render_field_label(
                buf,
                pad_x,
                y,
                "Notes",
                self.focused_field == 9,
                border_color,
            );
            let notes_h = footer_y.saturating_sub(y + 1).clamp(1, 5);
            if let Some(c) = self.description_input.render(
                Rect::new(field_x, y, field_w, notes_h),
                buf,
                self.focused_field == 9,
            ) {
                if self.focused_field == 9 {
                    cursor_pos = Some(c);
                }
            }
            y = y.saturating_add(notes_h);
        }

        // Autocomplete dropdown overlay
        if self.autocomplete.is_visible() && footer_y > inner.y + 3 {
            let drop_h = (self.autocomplete.suggestions.len() as u16).min(5);
            let drop_y = footer_y.saturating_sub(drop_h + 1);
            render_autocomplete_dropdown(
                Rect::new(field_x, drop_y, field_w, drop_h),
                buf,
                &self.autocomplete,
            );
        }

        // Validation error line
        if let Some(ref err) = self.error {
            let ey = footer_y.saturating_sub(1).max(y);
            if ey < footer_y {
                buf.set_line(
                    pad_x,
                    ey,
                    &Line::from(Span::styled(
                        truncate_display(err, usize::from(text_w)),
                        theme::error_style(),
                    )),
                    text_w,
                );
            }
        }

        // Footer hints
        buf.set_line(
            pad_x,
            footer_y,
            &Line::from(vec![
                Span::styled("Enter/Ctrl-s", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Save  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Tab", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Next  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Ctrl-v", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" $EDITOR  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Ctrl-o", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" OOO  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc×2", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Close", theme::key_label_style().bg(Color::Reset)),
            ]),
            text_w,
        );

        if self.discard_modal.open {
            self.discard_modal.render(area, buf);
            return None;
        }
        cursor_pos
    }
}

fn render_field_label(buf: &mut Buffer, x: u16, y: u16, label: &str, focused: bool, accent: Color) {
    let prefix = if focused { "▸ " } else { "  " };
    let style = if focused {
        Style::default().fg(accent).add_modifier(Modifier::BOLD)
    } else {
        theme::muted_style()
    };
    buf.set_line(
        x,
        y,
        &Line::from(Span::styled(format!("{prefix}{label}:"), style)),
        12,
    );
}

// ---------------------------------------------------------------------------
// 3. Recurring Edit / Delete Scope Modal (`58×12`, RED delete / BLUE edit)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecurringOpKind {
    Edit,
    Delete,
}

#[derive(Debug, Clone)]
pub struct RecurringScopeModal {
    pub open: bool,
    pub kind: RecurringOpKind,
    pub event_id: String,
    pub event_summary: String,
    /// `false` = This event only, `true` = All events in the series
    pub all_events: bool,
}

impl Default for RecurringScopeModal {
    fn default() -> Self {
        Self {
            open: false,
            kind: RecurringOpKind::Edit,
            event_id: String::new(),
            event_summary: String::new(),
            all_events: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecurringScopeAction {
    None,
    Close,
    Confirm {
        kind: RecurringOpKind,
        event_id: String,
        all_events: bool,
    },
}

impl RecurringScopeModal {
    pub fn open_for(&mut self, kind: RecurringOpKind, ev: &CalendarEvent) {
        self.open = true;
        self.kind = kind;
        self.event_id = ev.id.clone();
        self.event_summary = ev.summary.clone();
        self.all_events = false;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> RecurringScopeAction {
        if !self.open {
            return RecurringScopeAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.close();
                RecurringScopeAction::Close
            }
            KeyCode::Char('t') => {
                self.all_events = false;
                let act = RecurringScopeAction::Confirm {
                    kind: self.kind,
                    event_id: self.event_id.clone(),
                    all_events: false,
                };
                self.close();
                act
            }
            KeyCode::Char('a') => {
                self.all_events = true;
                let act = RecurringScopeAction::Confirm {
                    kind: self.kind,
                    event_id: self.event_id.clone(),
                    all_events: true,
                };
                self.close();
                act
            }
            KeyCode::Char('j')
            | KeyCode::Char('k')
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Tab => {
                self.all_events = !self.all_events;
                RecurringScopeAction::None
            }
            KeyCode::Enter => {
                let act = RecurringScopeAction::Confirm {
                    kind: self.kind,
                    event_id: self.event_id.clone(),
                    all_events: self.all_events,
                };
                self.close();
                act
            }
            _ => RecurringScopeAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 32 || area.height < 10 {
            return;
        }
        let popup = centered_fixed_rect(58.min(area.width.saturating_sub(2)), 12, area);
        Clear.render(popup, buf);
        fill_modal_bg(popup, buf);

        let (title, border_color) = match self.kind {
            RecurringOpKind::Edit => (" Edit Recurring Event ", theme::MOCHA_BLUE),
            RecurringOpKind::Delete => (" Delete Recurring Event ", theme::MOCHA_RED),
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
        let w = inner.width.saturating_sub(2);
        buf.set_line(
            pad_x,
            inner.y,
            &Line::from(Span::styled(
                truncate_display(&self.event_summary, usize::from(w)),
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .add_modifier(Modifier::BOLD),
            )),
            w,
        );

        let opt = |selected: bool, label: &str| -> Line<'static> {
            let radio = if selected { "●" } else { "○" };
            let st = if selected {
                Style::default()
                    .fg(border_color)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::subtext_style()
            };
            Line::from(Span::styled(format!(" {radio} {label}"), st))
        };

        buf.set_line(
            pad_x,
            inner.y + 3,
            &opt(!self.all_events, "[t] This event only"),
            w,
        );
        buf.set_line(
            pad_x,
            inner.y + 4,
            &opt(self.all_events, "[a] All events in the series"),
            w,
        );

        let fy = inner.y + inner.height - 1;
        buf.set_line(
            pad_x,
            fy,
            &Line::from(vec![
                Span::styled("t/a", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Pick  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Enter", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Confirm  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
            ]),
            w,
        );
    }
}

// ---------------------------------------------------------------------------
// 4. Delete Confirm Modal (`54×9`, RED border)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct DeleteConfirmModal {
    pub open: bool,
    pub event_id: String,
    pub event_summary: String,
    pub delete_series: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteConfirmAction {
    None,
    Cancel,
    Confirm {
        event_id: String,
        delete_series: bool,
    },
}

impl DeleteConfirmModal {
    pub fn open_for(&mut self, ev: &CalendarEvent, delete_series: bool) {
        self.open = true;
        self.event_id = ev.id.clone();
        self.event_summary = ev.summary.clone();
        self.delete_series = delete_series;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DeleteConfirmAction {
        if !self.open {
            return DeleteConfirmAction::None;
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => {
                let act = DeleteConfirmAction::Confirm {
                    event_id: self.event_id.clone(),
                    delete_series: self.delete_series,
                };
                self.close();
                act
            }
            _ => {
                self.close();
                DeleteConfirmAction::Cancel
            }
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 30 || area.height < 8 {
            return;
        }
        let popup = centered_fixed_rect(54.min(area.width.saturating_sub(2)), 9, area);
        Clear.render(popup, buf);
        fill_modal_bg(popup, buf);

        let block = Block::default()
            .title(Span::styled(
                " Delete Event ",
                Style::default()
                    .fg(theme::MOCHA_RED)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_RED).bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let pad_x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        let prompt = if self.delete_series {
            "Delete all events in this recurring series?"
        } else {
            "Delete this calendar event?"
        };
        buf.set_line(
            pad_x,
            inner.y + 1,
            &Line::from(Span::styled(prompt, theme::text_style())),
            w,
        );
        buf.set_line(
            pad_x,
            inner.y + 2,
            &Line::from(Span::styled(
                truncate_display(&self.event_summary, usize::from(w)),
                Style::default()
                    .fg(theme::MOCHA_RED)
                    .add_modifier(Modifier::BOLD),
            )),
            w,
        );

        let fy = inner.y + inner.height - 1;
        buf.set_line(
            pad_x,
            fy,
            &Line::from(vec![
                Span::styled("[y / Enter]", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Delete  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Any other key", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
            ]),
            w,
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Move Confirm Modal (`72×10`, GREEN border)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct MoveConfirmModal {
    pub open: bool,
    pub event_id: String,
    pub event_summary: String,
    pub old_time_desc: String,
    pub new_time_desc: String,
    pub guest_count: usize,
    pub target_slot: Option<CandidateSlot>,
}

#[derive(Debug, Clone)]
pub enum MoveConfirmAction {
    None,
    Cancel,
    Execute {
        event_id: String,
        slot: CandidateSlot,
        notify_guests: bool,
    },
}

impl MoveConfirmModal {
    pub fn open_for(&mut self, ev: &CalendarEvent, slot: CandidateSlot, guest_count: usize) {
        self.open = true;
        self.event_id = ev.id.clone();
        self.event_summary = ev.summary.clone();
        let old_date = ev
            .start_local()
            .map(|dt| dt.format("%a %b %-d").to_string())
            .unwrap_or_default();
        self.old_time_desc = format!("{old_date} {}", ev.time_range_display());
        self.new_time_desc = format!(
            "{} {:02}:{:02}–{:02}:{:02}",
            slot.date.format("%a %b %-d"),
            slot.start_mins / 60,
            slot.start_mins % 60,
            (slot.end_mins / 60) % 24,
            slot.end_mins % 60
        );
        self.guest_count = guest_count;
        self.target_slot = Some(slot);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.target_slot = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> MoveConfirmAction {
        if !self.open {
            return MoveConfirmAction::None;
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => {
                if let Some(slot) = self.target_slot.clone() {
                    let id = self.event_id.clone();
                    self.close();
                    return MoveConfirmAction::Execute {
                        event_id: id,
                        slot,
                        notify_guests: true,
                    };
                }
                self.close();
                MoveConfirmAction::Cancel
            }
            KeyCode::Char('s') => {
                if let Some(slot) = self.target_slot.clone() {
                    let id = self.event_id.clone();
                    self.close();
                    return MoveConfirmAction::Execute {
                        event_id: id,
                        slot,
                        notify_guests: false,
                    };
                }
                self.close();
                MoveConfirmAction::Cancel
            }
            KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => {
                self.close();
                MoveConfirmAction::Cancel
            }
            _ => MoveConfirmAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || area.width < 36 || area.height < 9 {
            return;
        }
        let popup = centered_fixed_rect(72.min(area.width.saturating_sub(2)), 10, area);
        Clear.render(popup, buf);
        fill_modal_bg(popup, buf);

        let block = Block::default()
            .title(Span::styled(
                " Confirm Move Event ",
                Style::default()
                    .fg(theme::MOCHA_GREEN)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_GREEN).bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let pad_x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        buf.set_line(
            pad_x,
            inner.y,
            &Line::from(Span::styled(
                truncate_display(&self.event_summary, usize::from(w)),
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .add_modifier(Modifier::BOLD),
            )),
            w,
        );
        buf.set_line(
            pad_x,
            inner.y + 2,
            &Line::from(vec![
                Span::styled("From: ", theme::muted_style()),
                Span::styled(self.old_time_desc.clone(), theme::subtext_style()),
            ]),
            w,
        );
        buf.set_line(
            pad_x,
            inner.y + 3,
            &Line::from(vec![
                Span::styled("To:   ", theme::muted_style()),
                Span::styled(
                    self.new_time_desc.clone(),
                    Style::default()
                        .fg(theme::MOCHA_GREEN)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            w,
        );
        let guest_noun = if self.guest_count == 1 {
            "guest"
        } else {
            "guests"
        };
        buf.set_line(
            pad_x,
            inner.y + 5,
            &Line::from(Span::styled(
                format!(
                    "Notify {} other {guest_noun} about the new time?",
                    self.guest_count
                ),
                theme::subtext_style(),
            )),
            w,
        );

        let fy = inner.y + inner.height - 1;
        buf.set_line(
            pad_x,
            fy,
            &Line::from(vec![
                Span::styled("[y/Enter]", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(
                    " Move & Notify  ",
                    theme::key_label_style().bg(Color::Reset),
                ),
                Span::styled("[s]", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(
                    " Move Silently  ",
                    theme::key_label_style().bg(Color::Reset),
                ),
                Span::styled("[n/Esc]", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Cancel", theme::key_label_style().bg(Color::Reset)),
            ]),
            w,
        );
    }
}

// ---------------------------------------------------------------------------
// 6. WorkLocation Modal (`w`, `58×13`, BLUE border)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkLocChoice {
    #[default]
    Home,
    Office,
    Custom,
}

#[derive(Debug, Clone)]
pub struct WorkLocationModal {
    pub open: bool,
    pub date: NaiveDate,
    pub choice: WorkLocChoice,
    pub editing_label: bool,
    pub label_input: ViInput,
    pub initial_label: String,
    pub preferred_location: String,
    pub discard_modal: DiscardModal,
}

impl Default for WorkLocationModal {
    fn default() -> Self {
        Self {
            open: false,
            date: crate::models::now_local().date_naive(),
            choice: WorkLocChoice::Home,
            editing_label: false,
            label_input: ViInput::new(false, ViMode::Insert)
                .with_placeholder("Office or custom label"),
            initial_label: String::new(),
            preferred_location: String::new(),
            discard_modal: DiscardModal::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkLocationAction {
    None,
    Close,
    Submit {
        date: NaiveDate,
        location: WorkLocationType,
    },
}

impl WorkLocationModal {
    pub fn open_for(
        &mut self,
        date: NaiveDate,
        existing: Option<&WorkLocationType>,
        preferred_location: Option<&str>,
    ) {
        self.open = true;
        self.date = date;
        self.editing_label = false;
        self.preferred_location = preferred_location.unwrap_or("").trim().to_string();
        self.discard_modal.open = false;

        match existing {
            Some(WorkLocationType::Office(lbl)) => {
                self.choice = WorkLocChoice::Office;
                self.initial_label = lbl.clone();
            }
            Some(WorkLocationType::Custom(lbl)) => {
                self.choice = WorkLocChoice::Custom;
                self.initial_label = lbl.clone();
            }
            _ => {
                self.choice = WorkLocChoice::Home;
                self.initial_label = self.preferred_location.clone();
            }
        }
        self.label_input.set_text(&self.initial_label);
        self.label_input.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.editing_label = false;
        self.discard_modal.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> WorkLocationAction {
        if !self.open {
            return WorkLocationAction::None;
        }
        if self.discard_modal.open {
            match self.discard_modal.handle_key(key) {
                DiscardAction::Discard => {
                    self.close();
                    return WorkLocationAction::Close;
                }
                DiscardAction::Cancel | DiscardAction::None => return WorkLocationAction::None,
            }
        }

        if self.editing_label {
            if key.code == KeyCode::Tab {
                self.editing_label = false;
                return WorkLocationAction::None;
            }
            if key.code == KeyCode::Esc && self.label_input.mode() == ViMode::Normal {
                return self.request_close();
            }
            match self.label_input.handle_key(key) {
                ViAction::Submit => return self.build_submit(),
                ViAction::Escape => return self.request_close(),
                _ => return WorkLocationAction::None,
            }
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.request_close(),
            KeyCode::Char('h') => {
                self.choice = WorkLocChoice::Home;
                let act = WorkLocationAction::Submit {
                    date: self.date,
                    location: WorkLocationType::Home,
                };
                self.close();
                act
            }
            KeyCode::Char('o') => {
                self.choice = WorkLocChoice::Office;
                if self.label_input.text().trim().is_empty() && !self.preferred_location.is_empty()
                {
                    self.label_input.set_text(&self.preferred_location);
                }
                self.editing_label = true;
                self.label_input.set_mode(ViMode::Insert);
                WorkLocationAction::None
            }
            KeyCode::Char('c') => {
                self.choice = WorkLocChoice::Custom;
                self.editing_label = true;
                self.label_input.set_mode(ViMode::Insert);
                WorkLocationAction::None
            }
            KeyCode::Tab | KeyCode::Char('i') => {
                if self.choice == WorkLocChoice::Home {
                    self.choice = WorkLocChoice::Office;
                }
                self.editing_label = true;
                self.label_input.set_mode(ViMode::Insert);
                WorkLocationAction::None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.choice = match self.choice {
                    WorkLocChoice::Home => WorkLocChoice::Office,
                    WorkLocChoice::Office => WorkLocChoice::Custom,
                    WorkLocChoice::Custom => WorkLocChoice::Home,
                };
                WorkLocationAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.choice = match self.choice {
                    WorkLocChoice::Home => WorkLocChoice::Custom,
                    WorkLocChoice::Office => WorkLocChoice::Home,
                    WorkLocChoice::Custom => WorkLocChoice::Office,
                };
                WorkLocationAction::None
            }
            KeyCode::Enter => self.build_submit(),
            _ => WorkLocationAction::None,
        }
    }

    fn request_close(&mut self) -> WorkLocationAction {
        if self.editing_label && self.label_input.text().trim() != self.initial_label.trim() {
            self.discard_modal.open = true;
            self.discard_modal.message = "Discard working location changes?".to_string();
            self.discard_modal.selected = 0;
            WorkLocationAction::None
        } else {
            self.close();
            WorkLocationAction::Close
        }
    }

    fn build_submit(&mut self) -> WorkLocationAction {
        let lbl = self.label_input.text().trim().to_string();
        let loc = match self.choice {
            WorkLocChoice::Home => WorkLocationType::Home,
            WorkLocChoice::Office => WorkLocationType::Office(lbl),
            WorkLocChoice::Custom => WorkLocationType::Custom(lbl),
        };
        let act = WorkLocationAction::Submit {
            date: self.date,
            location: loc,
        };
        self.close();
        act
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 32 || area.height < 11 {
            return None;
        }
        let popup = centered_fixed_rect(58.min(area.width.saturating_sub(2)), 13, area);
        Clear.render(popup, buf);
        fill_modal_bg(popup, buf);

        let block = Block::default()
            .title(Span::styled(
                format!(" Working Location — {} ", self.date.format("%a %b %-d")),
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        let pad_x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        let opts = [
            (
                WorkLocChoice::Home,
                format!("[h] {} Home (instant)", icons::HOME),
            ),
            (
                WorkLocChoice::Office,
                format!("[o] {} Office", icons::OFFICE),
            ),
            (
                WorkLocChoice::Custom,
                format!("[c] {} Custom location", icons::PIN),
            ),
        ];

        for (i, (ch, label)) in opts.iter().enumerate() {
            let active = self.choice == *ch;
            let radio = if active { "●" } else { "○" };
            let st = if active && !self.editing_label {
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD)
            } else if active {
                Style::default().fg(theme::MOCHA_TEXT)
            } else {
                theme::subtext_style()
            };
            buf.set_line(
                pad_x,
                inner.y + 1 + i as u16,
                &Line::from(Span::styled(format!(" {radio} {label}"), st)),
                w,
            );
        }

        let label_style = if self.editing_label {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::muted_style()
        };
        buf.set_line(
            pad_x,
            inner.y + 5,
            &Line::from(Span::styled("Label (Tab/i to edit):", label_style)),
            w,
        );
        let cursor =
            self.label_input
                .render(Rect::new(pad_x, inner.y + 6, w, 1), buf, self.editing_label);

        let fy = inner.y + inner.height - 1;
        buf.set_line(
            pad_x,
            fy,
            &Line::from(vec![
                Span::styled("h", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Home  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("o/c", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(
                    " Office/Custom  ",
                    theme::key_label_style().bg(Color::Reset),
                ),
                Span::styled("Enter", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Save  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Close", theme::key_label_style().bg(Color::Reset)),
            ]),
            w,
        );

        if self.discard_modal.open {
            self.discard_modal.render(area, buf);
            return None;
        }
        if self.editing_label {
            cursor
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Helpers
// ---------------------------------------------------------------------------

fn fill_modal_bg(rect: Rect, buf: &mut Buffer) {
    for y in rect.y..rect.y + rect.height {
        for x in rect.x..rect.x + rect.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(theme::modal_bg_style());
        }
    }
}

fn render_autocomplete_dropdown(area: Rect, buf: &mut Buffer, ac: &ContactAutocomplete) {
    if area.width < 10 || area.height == 0 || !ac.is_visible() {
        return;
    }
    let rows = usize::from(area.height).min(ac.suggestions.len());
    for (i, c) in ac.suggestions.iter().take(rows).enumerate() {
        let y = area.y + i as u16;
        let is_sel = i == ac.selected;
        let bg = if is_sel {
            theme::MOCHA_BLUE
        } else {
            theme::MOCHA_SURFACE0
        };
        let fg = if is_sel {
            theme::MOCHA_CRUST
        } else {
            theme::MOCHA_TEXT
        };
        let st = if is_sel {
            Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(fg).bg(bg)
        };
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(st);
        }
        let text = format!(" {} ", c.display_label());
        buf.set_line(
            area.x,
            y,
            &Line::from(Span::styled(
                truncate_display(&text, usize::from(area.width)),
                st,
            )),
            area.width,
        );
    }
}
