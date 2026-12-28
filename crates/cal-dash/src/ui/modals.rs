//! Floating modals for `cal-dash`: EventDetailsPopup, ViewPicker, ApiErrorModal, and Help builder.

use chrono_tz::{Tz, TZ_VARIANTS};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::{centered_fixed_rect, centered_rect, HelpEntry, HelpModal, HelpSection};
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::client::ApiErrorInfo;
use crate::config::icons;
use crate::models::{
    active_tz, format_rrule_human, format_tz_live_preview, now_local, parse_tz, same_timezone,
    secondary_tz, CalendarEvent, CalendarView, RsvpStatus, TIMEZONE_PRESETS,
};
use crate::ui::status_bar::truncate_display;

// ---------------------------------------------------------------------------
// Event Details Popup (Enter / o)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct EventDetailsPopup {
    pub open: bool,
    pub scroll: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventDetailsAction {
    None,
    Close,
    JoinMeet,
    OpenMap,
    OpenWebLink,
    Rsvp(RsvpStatus),
    OpenRecurringRsvp,
    Edit,
    Move,
}

impl EventDetailsPopup {
    pub fn open(&mut self) {
        self.open = true;
        self.scroll = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.scroll = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> EventDetailsAction {
        if !self.open {
            return EventDetailsAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('o') | KeyCode::Enter => {
                self.close();
                EventDetailsAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1);
                EventDetailsAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
                EventDetailsAction::None
            }
            KeyCode::Char('d') if ctrl => {
                self.scroll = self.scroll.saturating_add(8);
                EventDetailsAction::None
            }
            KeyCode::Char('u') if ctrl => {
                self.scroll = self.scroll.saturating_sub(8);
                EventDetailsAction::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(10);
                EventDetailsAction::None
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(10);
                EventDetailsAction::None
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.scroll = 0;
                EventDetailsAction::None
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.scroll = usize::MAX / 2;
                EventDetailsAction::None
            }
            KeyCode::Char('J') => EventDetailsAction::JoinMeet,
            KeyCode::Char('M') => EventDetailsAction::OpenMap,
            KeyCode::Char('O') => {
                self.close();
                EventDetailsAction::OpenWebLink
            }
            KeyCode::Char('y') => EventDetailsAction::Rsvp(RsvpStatus::Accepted),
            KeyCode::Char('m') => EventDetailsAction::Rsvp(RsvpStatus::Tentative),
            KeyCode::Char('n') => EventDetailsAction::Rsvp(RsvpStatus::Declined),
            KeyCode::Char('r') => {
                self.close();
                EventDetailsAction::OpenRecurringRsvp
            }
            KeyCode::Char('e') => {
                self.close();
                EventDetailsAction::Edit
            }
            KeyCode::Char('f') => {
                self.close();
                EventDetailsAction::Move
            }
            _ => EventDetailsAction::None,
        }
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        event: &CalendarEvent,
        is_conflict: bool,
        hyperlinks: &mut HyperlinkRegistry,
    ) {
        if !self.open || area.width < 28 || area.height < 10 {
            return;
        }
        let popup = centered_rect(76, 80, area);
        Clear.render(popup, buf);
        for y in popup.y..popup.y + popup.height {
            for x in popup.x..popup.x + popup.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(theme::modal_bg_style());
            }
        }

        let block = Block::default()
            .title(Span::styled(
                " Event Details ",
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style().bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        if inner.width < 10 || inner.height < 4 {
            return;
        }

        let body_h = inner.height.saturating_sub(1);
        let body_rect = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), body_h);
        let footer_rect = Rect::new(
            inner.x + 1,
            inner.y + body_h,
            inner.width.saturating_sub(2),
            1,
        );

        let lines = build_event_detail_lines(event, is_conflict, None, false, hyperlinks);
        let max_scroll = lines.len().saturating_sub(usize::from(body_h));
        self.scroll = self.scroll.min(max_scroll);

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((self.scroll as u16, 0))
            .style(theme::modal_bg_style())
            .render(body_rect, buf);

        let hint_line = Line::from(vec![
            Span::styled("j/k", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Scroll  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("J", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Meet  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("M", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Map  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("O", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Links  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("y/m/n/r", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" RSVP  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("e", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Edit  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("f", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Move  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("Esc/o", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Close", theme::key_label_style().bg(Color::Reset)),
        ]);
        buf.set_line(footer_rect.x, footer_rect.y, &hint_line, footer_rect.width);
    }
}

fn build_event_detail_lines(
    event: &CalendarEvent,
    is_conflict: bool,
    timing_badge: Option<&str>,
    is_alert_modal: bool,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    if let Some(badge) = timing_badge {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::BELL),
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                badge.to_string(),
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::default());
    }

    // Title
    let mut title_spans = Vec::new();
    match event.event_type.as_str() {
        "focusTime" => title_spans.push(Span::styled(
            format!("{} ", icons::FOCUS),
            Style::default().fg(theme::MOCHA_TEAL),
        )),
        "outOfOffice" => title_spans.push(Span::styled(
            format!("{} ", icons::OOO),
            Style::default().fg(theme::MOCHA_MAROON),
        )),
        _ => {}
    }
    let mut title_style = Style::default()
        .fg(theme::MOCHA_TEXT)
        .add_modifier(Modifier::BOLD);
    if event.self_rsvp == RsvpStatus::Declined {
        title_style = Style::default()
            .fg(theme::MOCHA_OVERLAY0)
            .add_modifier(Modifier::CROSSED_OUT);
    }
    title_spans.push(Span::styled(event.summary.clone(), title_style));
    if is_conflict {
        title_spans.push(Span::styled(
            format!("  {} Conflict", icons::WARN),
            Style::default()
                .fg(theme::MOCHA_RED)
                .add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(title_spans));

    // Date & Time
    let date_prefix = if let Some(dt) = event.start_local() {
        dt.format("%a, %b %-d, %Y · ").to_string()
    } else if let Some(sd) = event.start_date {
        sd.format("%a, %b %-d, %Y · ").to_string()
    } else {
        String::new()
    };
    let mut time_spans = vec![
        Span::styled(
            format!("{} ", icons::CLOCK),
            Style::default().fg(theme::MOCHA_BLUE),
        ),
        Span::styled(
            format!("{date_prefix}{}", event.time_range_display()),
            theme::text_style(),
        ),
    ];
    if let Some(sec) = event.secondary_time_range_display() {
        time_spans.push(Span::styled(
            format!("  ({sec})"),
            Style::default().fg(theme::MOCHA_PEACH),
        ));
    }
    lines.push(Line::from(time_spans));

    // Recurrence
    if event.is_recurring() {
        let rec_text = format_rrule_human(&event.recurrence_rules)
            .unwrap_or_else(|| "Recurring event".to_string());
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::RECURRING),
                Style::default().fg(theme::MOCHA_MAUVE),
            ),
            Span::styled(rec_text, theme::subtext_style()),
        ]));
    }

    // Status / OOO or RSVP
    if event.event_type == "outOfOffice" {
        let mode_label = event
            .ooo_decline_mode
            .map(|m| m.label())
            .unwrap_or("Out of Office");
        lines.push(Line::from(vec![
            Span::styled("OOO Policy: ", theme::muted_style()),
            Span::styled(
                format!(" {mode_label} "),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_MAROON)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        if let Some(ref msg) = event.ooo_decline_message {
            lines.push(Line::from(vec![
                Span::styled("Decline msg: ", theme::muted_style()),
                Span::styled(msg.clone(), theme::subtext_style()),
            ]));
        }
    } else {
        let (badge_fg, badge_bg) = match event.self_rsvp {
            RsvpStatus::Accepted => (theme::MOCHA_CRUST, theme::MOCHA_GREEN),
            RsvpStatus::Tentative => (theme::MOCHA_CRUST, theme::MOCHA_PEACH),
            RsvpStatus::Declined => (theme::MOCHA_CRUST, theme::MOCHA_RED),
            RsvpStatus::NeedsAction => (theme::MOCHA_CRUST, theme::MOCHA_YELLOW),
        };
        lines.push(Line::from(vec![
            Span::styled("Your RSVP: ", theme::muted_style()),
            Span::styled(
                format!(" {} ", event.self_rsvp.label()),
                Style::default()
                    .fg(badge_fg)
                    .bg(badge_bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    // Meet link (OSC 8)
    if let Some(ref url) = event.hangout_link {
        let label = event.short_meet_label().unwrap_or_else(|| url.clone());
        let tag = hyperlinks.register(url.clone());
        let join_hint = if is_alert_modal {
            "  [y/Enter Join]"
        } else {
            "  [J Join]"
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::MEET),
                Style::default().fg(theme::MOCHA_GREEN),
            ),
            Span::styled(label, theme::link_style().underline_color(tag)),
            Span::styled(join_hint, theme::muted_style()),
        ]));
    }

    // Locations + Google Maps OSC 8 link
    for loc in event.all_locations() {
        let mut loc_spans = vec![Span::styled(
            format!("{} ", icons::PIN),
            Style::default().fg(theme::MOCHA_PEACH),
        )];
        if let Some(maps_url) = CalendarEvent::google_maps_url_for_location(&loc) {
            let tag = hyperlinks.register(maps_url);
            loc_spans.push(Span::styled(loc, theme::link_style().underline_color(tag)));
            loc_spans.push(Span::styled("  [M Map]", theme::muted_style()));
        } else {
            loc_spans.push(Span::styled(loc, theme::text_style()));
        }
        lines.push(Line::from(loc_spans));
    }

    // Web link (OSC 8)
    if let Some(ref html_url) = event.html_link {
        let tag = hyperlinks.register(html_url.clone());
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::LINK),
                Style::default().fg(theme::MOCHA_SAPPHIRE),
            ),
            Span::styled(
                "Open in Google Calendar ↗",
                theme::link_style().underline_color(tag),
            ),
            Span::styled("  [O Web]", theme::muted_style()),
        ]));
    }

    // Attachments (OSC 8)
    let attachments = event.all_attachments();
    if !attachments.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "Attachments:",
            theme::heading_style(),
        )));
        for att in attachments {
            let tag = hyperlinks.register(att.file_url.clone());
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {} ", icons::NOTES),
                    Style::default().fg(theme::MOCHA_SKY),
                ),
                Span::styled(att.title, theme::link_style().underline_color(tag)),
            ]));
        }
    }

    // Organizer & Attendees
    if let Some(ref org) = event.organizer_email {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("Organizer: ", theme::muted_style()),
            Span::styled(org.clone(), theme::subtext_style()),
        ]));
    }

    if !event.attendees.is_empty() {
        if let Some(summary) = event.attendee_acceptance_summary() {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", icons::USERS),
                    Style::default().fg(theme::MOCHA_LAVENDER),
                ),
                Span::styled(summary, theme::heading_style()),
            ]));
        }
        for att in &event.attendees {
            let (icon, color) = match att.response_status {
                RsvpStatus::Accepted => (icons::CHECK, theme::MOCHA_GREEN),
                RsvpStatus::Declined => (icons::CROSS, theme::MOCHA_RED),
                RsvpStatus::Tentative => (icons::QUESTION, theme::MOCHA_PEACH),
                RsvpStatus::NeedsAction => (icons::NEEDS_ACTION, theme::MOCHA_YELLOW),
            };
            let mut spans = vec![
                Span::styled(format!("  {icon} "), Style::default().fg(color)),
                Span::styled(
                    format!("{}{}", att.short_name(), att.role_suffix()),
                    theme::text_style(),
                ),
            ];
            if att.display_name.is_some() && !att.email.is_empty() {
                spans.push(Span::styled(
                    format!(" <{}>", att.email),
                    theme::muted_style(),
                ));
            }
            if let Some(ref comment) = att.comment {
                spans.push(Span::styled(
                    format!(" — \"{comment}\""),
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::ITALIC),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    // Description
    if let Some(ref desc) = event.description {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "Description:",
            theme::heading_style(),
        )));
        for line in desc.lines() {
            lines.push(Line::from(Span::styled(
                line.to_string(),
                theme::subtext_style(),
            )));
        }
    }

    lines
}

// ---------------------------------------------------------------------------
// View Picker Modal (`v`, `d`/`w`/`m`/`y`/`s`/`f`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ViewPickerModal {
    pub open: bool,
    pub selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewPickerAction {
    None,
    Close,
    Select(CalendarView),
}

impl ViewPickerModal {
    pub fn open_with_current(&mut self, current: CalendarView) {
        self.open = true;
        self.selected = CalendarView::ALL
            .iter()
            .position(|&v| v == current)
            .unwrap_or(1);
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ViewPickerAction {
        if !self.open {
            return ViewPickerAction::None;
        }
        let len = CalendarView::ALL.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('v') => {
                self.close();
                ViewPickerAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.selected = (self.selected + 1) % len;
                ViewPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = (self.selected + len - 1) % len;
                ViewPickerAction::None
            }
            KeyCode::Enter => {
                let chosen = CalendarView::ALL[self.selected];
                self.close();
                ViewPickerAction::Select(chosen)
            }
            KeyCode::Char(c) => {
                if let Some(view) = CalendarView::from_key_char(c) {
                    self.close();
                    ViewPickerAction::Select(view)
                } else {
                    ViewPickerAction::None
                }
            }
            _ => ViewPickerAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, current: CalendarView) {
        if !self.open || area.width < 30 || area.height < 10 {
            return;
        }
        let popup = centered_fixed_rect(54, 12, area);
        Clear.render(popup, buf);
        for y in popup.y..popup.y + popup.height {
            for x in popup.x..popup.x + popup.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(theme::modal_bg_style());
            }
        }

        let block = Block::default()
            .title(Span::styled(
                " Switch Calendar View ",
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style().bg(Color::Reset))
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        for (idx, &view) in CalendarView::ALL.iter().enumerate() {
            let y = inner.y + idx as u16;
            if y >= inner.y + inner.height.saturating_sub(2) {
                break;
            }
            let is_sel = idx == self.selected;
            let is_cur = view == current;
            let row_bg = if is_sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };

            let marker = if is_cur { "●" } else { " " };
            let key_str = format!("[{}]", view.key_char());
            let label = format!("{:<9}", view.label());

            let line = Line::from(vec![
                Span::styled(
                    format!(" {marker} "),
                    Style::default().fg(theme::MOCHA_GREEN).bg(row_bg),
                ),
                Span::styled(
                    key_str,
                    Style::default()
                        .fg(theme::MOCHA_PEACH)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ", Style::default().bg(row_bg)),
                Span::styled(
                    label,
                    Style::default()
                        .fg(if is_sel {
                            theme::MOCHA_BLUE
                        } else {
                            theme::MOCHA_TEXT
                        })
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    view.description(),
                    Style::default().fg(theme::MOCHA_SUBTEXT0).bg(row_bg),
                ),
            ]);

            if is_sel {
                for x in inner.x..inner.x + inner.width {
                    buf[(x, y)].set_bg(row_bg);
                }
            }
            buf.set_line(inner.x, y, &line, inner.width);
        }

        let footer_y = inner.y + inner.height.saturating_sub(1);
        let hint = Line::from(vec![
            Span::styled(" d/w/m/y/s/f", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Jump  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("Enter", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Select  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Close", theme::key_label_style().bg(Color::Reset)),
        ]);
        buf.set_line(inner.x, footer_y, &hint, inner.width);
    }
}

// ---------------------------------------------------------------------------
// API Error Modal (Clickable GCP Calendar API Enablement URL)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ApiErrorModal {
    pub info: Option<ApiErrorInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiErrorAction {
    None,
    Close,
    OpenUrl(String),
    Retry,
    OpenLogin,
}

impl ApiErrorModal {
    pub fn show(&mut self, info: ApiErrorInfo) {
        self.info = Some(info);
    }

    pub fn is_open(&self) -> bool {
        self.info.is_some()
    }

    pub fn close(&mut self) {
        self.info = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ApiErrorAction {
        let Some(ref info) = self.info else {
            return ApiErrorAction::None;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.close();
                ApiErrorAction::Close
            }
            KeyCode::Char('o') | KeyCode::Enter => {
                if let Some(url) = info.activation_url.clone() {
                    ApiErrorAction::OpenUrl(url)
                } else if info.needs_reauth {
                    self.close();
                    ApiErrorAction::OpenLogin
                } else {
                    self.close();
                    ApiErrorAction::Retry
                }
            }
            KeyCode::Char('r') => {
                self.close();
                ApiErrorAction::Retry
            }
            KeyCode::Char('L') => {
                self.close();
                ApiErrorAction::OpenLogin
            }
            _ => ApiErrorAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, hyperlinks: &mut HyperlinkRegistry) {
        let Some(ref info) = self.info else {
            return;
        };
        if area.width < 30 || area.height < 10 {
            return;
        }
        let popup = centered_fixed_rect(72.min(area.width.saturating_sub(4)), 13, area);
        Clear.render(popup, buf);
        for y in popup.y..popup.y + popup.height {
            for x in popup.x..popup.x + popup.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(theme::modal_bg_style());
            }
        }

        let block = Block::default()
            .title(Span::styled(
                format!(" {} {} ", icons::WARN, info.title),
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

        let body_h = inner.height.saturating_sub(1);
        let body_rect = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), body_h);
        let footer_rect = Rect::new(
            inner.x + 1,
            inner.y + body_h,
            inner.width.saturating_sub(2),
            1,
        );

        let mut lines = vec![
            Line::from(Span::styled(info.message.clone(), theme::text_style())),
            Line::default(),
        ];

        if let Some(ref url) = info.activation_url {
            let tag = hyperlinks.register(url.clone());
            lines.push(Line::from(vec![
                Span::styled("Enable API: ", theme::muted_style()),
                Span::styled(
                    "Open Google Cloud Console (Calendar API) ↗",
                    theme::link_style().underline_color(tag),
                ),
            ]));
            let display_url = if url.width() > usize::from(body_rect.width) {
                format!(
                    "{}…",
                    url.chars()
                        .take(usize::from(body_rect.width).saturating_sub(1))
                        .collect::<String>()
                )
            } else {
                url.clone()
            };
            lines.push(Line::from(Span::styled(
                display_url,
                theme::dim_style().underline_color(tag),
            )));
        }

        if info.needs_reauth {
            lines.push(Line::from(Span::styled(
                "Press L to launch the in-app OAuth Sign-In wizard and grant Calendar scope.",
                theme::warning_style(),
            )));
        }

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(theme::modal_bg_style())
            .render(body_rect, buf);

        let mut hint_spans = Vec::new();
        if info.activation_url.is_some() {
            hint_spans.push(Span::styled("o", theme::key_hint_style().bg(Color::Reset)));
            hint_spans.push(Span::styled(
                " Open Console  ",
                theme::key_label_style().bg(Color::Reset),
            ));
        }
        if info.needs_reauth {
            hint_spans.push(Span::styled("L", theme::key_hint_style().bg(Color::Reset)));
            hint_spans.push(Span::styled(
                " Sign In  ",
                theme::key_label_style().bg(Color::Reset),
            ));
        }
        hint_spans.push(Span::styled("r", theme::key_hint_style().bg(Color::Reset)));
        hint_spans.push(Span::styled(
            " Retry  ",
            theme::key_label_style().bg(Color::Reset),
        ));
        hint_spans.push(Span::styled(
            "Esc",
            theme::key_hint_style().bg(Color::Reset),
        ));
        hint_spans.push(Span::styled(
            " Dismiss",
            theme::key_label_style().bg(Color::Reset),
        ));
        buf.set_line(
            footer_rect.x,
            footer_rect.y,
            &Line::from(hint_spans),
            footer_rect.width,
        );
    }
}

// ---------------------------------------------------------------------------
// Dual Timezone Picker Modal (`z` Primary / `Z` Secondary)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimezoneTarget {
    Primary,
    Secondary,
}

#[derive(Debug, Clone)]
pub struct TimezoneModalState {
    pub open: bool,
    pub target: TimezoneTarget,
    pub selected_idx: usize,
    pub filter: String,
    pub editing_filter: bool,
}

impl Default for TimezoneModalState {
    fn default() -> Self {
        Self {
            open: false,
            target: TimezoneTarget::Primary,
            selected_idx: 0,
            filter: String::new(),
            editing_filter: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimezoneModalAction {
    None,
    Close,
    /// Apply timezone (or `None` to clear secondary TZ).
    Apply(TimezoneTarget, Option<Tz>),
}

impl TimezoneModalState {
    pub fn open_for(&mut self, target: TimezoneTarget, calendar_tz: Option<Tz>) {
        self.open = true;
        self.target = target;
        self.filter.clear();
        self.editing_filter = false;
        let list = self.candidates(calendar_tz);
        let focus_tz = match target {
            TimezoneTarget::Primary => Some(active_tz()),
            TimezoneTarget::Secondary => secondary_tz(),
        };
        self.selected_idx = focus_tz
            .and_then(|ftz| list.iter().position(|(tz, _)| same_timezone(*tz, ftz)))
            .unwrap_or(0);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.editing_filter = false;
        self.filter.clear();
    }

    /// Build the candidate list of `(Tz, label)` entries for the current filter state.
    pub fn candidates(&self, calendar_tz: Option<Tz>) -> Vec<(Tz, String)> {
        let q = self.filter.trim();
        if q.is_empty() {
            let mut out: Vec<(Tz, String)> = Vec::new();
            for &(iana, label) in TIMEZONE_PRESETS {
                if let Ok(tz) = iana.parse::<Tz>() {
                    out.push((tz, label.to_string()));
                }
            }
            for extra in [Some(active_tz()), secondary_tz(), calendar_tz]
                .into_iter()
                .flatten()
            {
                if !out.iter().any(|(tz, _)| *tz == extra) {
                    out.push((extra, extra.name().to_string()));
                }
            }
            return out;
        }

        let lower = q.to_ascii_lowercase();
        let mut out: Vec<(Tz, String)> = Vec::new();
        if let Some(exact) = parse_tz(q) {
            let label = TIMEZONE_PRESETS
                .iter()
                .find(|(iana, _)| iana.parse::<Tz>().ok() == Some(exact))
                .map(|(_, l)| (*l).to_string())
                .unwrap_or_else(|| exact.name().to_string());
            out.push((exact, label));
        }

        for &(iana, label) in TIMEZONE_PRESETS {
            if label.to_ascii_lowercase().contains(&lower)
                || iana.to_ascii_lowercase().contains(&lower)
            {
                if let Ok(tz) = iana.parse::<Tz>() {
                    if !out.iter().any(|(t, _)| *t == tz) {
                        out.push((tz, label.to_string()));
                    }
                }
            }
        }

        for &variant in TZ_VARIANTS.iter() {
            if out.len() >= 40 {
                break;
            }
            let name = variant.name();
            if name.to_ascii_lowercase().contains(&lower) && !out.iter().any(|(t, _)| *t == variant)
            {
                out.push((variant, name.to_string()));
            }
        }
        out
    }

    pub fn handle_key(&mut self, key: KeyEvent, calendar_tz: Option<Tz>) -> TimezoneModalAction {
        if !self.open {
            return TimezoneModalAction::None;
        }
        let candidates = self.candidates(calendar_tz);
        let len = candidates.len();
        if len > 0 {
            self.selected_idx = self.selected_idx.min(len - 1);
        } else {
            self.selected_idx = 0;
        }

        if self.editing_filter {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Esc => {
                    if !self.filter.is_empty() {
                        self.filter.clear();
                        self.selected_idx = 0;
                    } else {
                        self.editing_filter = false;
                    }
                }
                KeyCode::Tab => {
                    self.editing_filter = false;
                }
                KeyCode::Up => {
                    if len > 0 {
                        self.selected_idx = (self.selected_idx + len - 1) % len;
                    }
                }
                KeyCode::Down => {
                    if len > 0 {
                        self.selected_idx = (self.selected_idx + 1) % len;
                    }
                }
                KeyCode::Enter => {
                    let chosen = candidates
                        .get(self.selected_idx)
                        .map(|(tz, _)| *tz)
                        .or_else(|| parse_tz(&self.filter));
                    if let Some(tz) = chosen {
                        let target = self.target;
                        self.close();
                        return TimezoneModalAction::Apply(target, Some(tz));
                    }
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.selected_idx = 0;
                }
                KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    self.filter.push(c);
                    self.selected_idx = 0;
                }
                _ => {}
            }
            return TimezoneModalAction::None;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('z') | KeyCode::Char('Z') => {
                self.close();
                TimezoneModalAction::Close
            }
            KeyCode::Char('c') if self.target == TimezoneTarget::Secondary => {
                self.close();
                TimezoneModalAction::Apply(TimezoneTarget::Secondary, None)
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.selected_idx = (self.selected_idx + 1) % len;
                }
                TimezoneModalAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if len > 0 {
                    self.selected_idx = (self.selected_idx + len - 1) % len;
                }
                TimezoneModalAction::None
            }
            KeyCode::Char('/') => {
                self.editing_filter = true;
                TimezoneModalAction::None
            }
            KeyCode::Char('g') => {
                if let Some(tz) = calendar_tz {
                    let target = self.target;
                    self.close();
                    TimezoneModalAction::Apply(target, Some(tz))
                } else {
                    TimezoneModalAction::None
                }
            }
            KeyCode::Char(c @ '1'..='9') if self.filter.is_empty() => {
                let idx = (c as u8 - b'1') as usize;
                if let Some((tz, _)) = candidates.get(idx) {
                    let target = self.target;
                    let chosen = *tz;
                    self.close();
                    TimezoneModalAction::Apply(target, Some(chosen))
                } else {
                    TimezoneModalAction::None
                }
            }
            KeyCode::Enter => {
                if let Some((tz, _)) = candidates.get(self.selected_idx) {
                    let target = self.target;
                    let chosen = *tz;
                    self.close();
                    TimezoneModalAction::Apply(target, Some(chosen))
                } else {
                    TimezoneModalAction::None
                }
            }
            _ => TimezoneModalAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, calendar_tz: Option<Tz>) {
        if !self.open || area.width < 36 || area.height < 12 {
            return;
        }
        let popup = centered_fixed_rect(
            72.min(area.width.saturating_sub(2)),
            21.min(area.height.saturating_sub(2)),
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

        let (title, border_color) = match self.target {
            TimezoneTarget::Primary => (" Primary Timezone [z] ", theme::MOCHA_SAPPHIRE),
            TimezoneTarget::Secondary => (" Secondary Timezone [Z] ", theme::MOCHA_TEAL),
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

        if inner.width < 20 || inner.height < 6 {
            return;
        }

        let cur_primary = active_tz();
        let cur_secondary = secondary_tz();
        let mut y = inner.y;

        // Row 0: Current / 2nd TZ preview + [g] Use this or [c] Clear
        let header_line = match self.target {
            TimezoneTarget::Primary => {
                let mut spans = vec![
                    Span::styled(" Current: ", theme::muted_style()),
                    Span::styled(
                        format!(
                            "{}  {}",
                            cur_primary.name(),
                            format_tz_live_preview(cur_primary)
                        ),
                        Style::default()
                            .fg(theme::MOCHA_TEXT)
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if let Some(cal_tz) = calendar_tz {
                    spans.push(Span::styled("   [g] ", theme::key_hint_style()));
                    spans.push(Span::styled(
                        format!("Use this ({})", cal_tz.name()),
                        theme::subtext_style(),
                    ));
                }
                Line::from(spans)
            }
            TimezoneTarget::Secondary => {
                let mut spans = vec![Span::styled(" 2nd TZ:  ", theme::muted_style())];
                if let Some(sec) = cur_secondary {
                    spans.push(Span::styled(
                        format!("{}  {}", sec.name(), format_tz_live_preview(sec)),
                        Style::default()
                            .fg(theme::MOCHA_TEXT)
                            .add_modifier(Modifier::BOLD),
                    ));
                    spans.push(Span::styled("   [c] ", theme::key_hint_style()));
                    spans.push(Span::styled("Clear", theme::subtext_style()));
                } else {
                    spans.push(Span::styled(
                        "None (single timezone gutter)",
                        theme::dim_style(),
                    ));
                }
                Line::from(spans)
            }
        };
        buf.set_line(inner.x, y, &header_line, inner.width);
        y += 1;

        // Row 1: Editable Filter row or Presets [1-9] hint
        let filter_line = if self.editing_filter {
            Line::from(vec![
                Span::styled(
                    format!(" {} Filter: ", icons::SEARCH),
                    Style::default()
                        .fg(border_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(self.filter.clone(), theme::text_style()),
                Span::styled("▏", Style::default().fg(border_color)),
            ])
        } else if !self.filter.is_empty() {
            Line::from(vec![
                Span::styled(
                    format!(" {} Filter: ", icons::SEARCH),
                    Style::default().fg(theme::MOCHA_YELLOW),
                ),
                Span::styled(self.filter.clone(), theme::text_style()),
                Span::styled("  (/ edit)", theme::dim_style()),
            ])
        } else {
            Line::from(vec![
                Span::styled(format!(" {} Filter: ", icons::SEARCH), theme::muted_style()),
                Span::styled(
                    "Presets [1-9]  ·  press / to search all IANA zones",
                    theme::dim_style(),
                ),
            ])
        };
        buf.set_line(inner.x, y, &filter_line, inner.width);
        y += 1;

        // Separator
        for x in inner.x..inner.x + inner.width {
            buf[(x, y)]
                .set_symbol("─")
                .set_style(Style::default().fg(theme::MOCHA_SURFACE1));
        }
        y += 1;

        // Selectable candidate list
        let footer_y = inner.y + inner.height - 1;
        let list_h = usize::from(footer_y.saturating_sub(y));
        let candidates = self.candidates(calendar_tz);

        if candidates.is_empty() {
            if list_h > 0 {
                buf.set_line(
                    inner.x + 1,
                    y,
                    &Line::from(Span::styled(
                        "No matching timezones (try e.g. Tokyo, HKT, Europe/Paris).",
                        theme::warning_style(),
                    )),
                    inner.width.saturating_sub(1),
                );
            }
        } else {
            let sel = self.selected_idx.min(candidates.len() - 1);
            let scroll = if sel >= list_h && list_h > 0 {
                sel + 1 - list_h
            } else {
                0
            };

            for (vis_i, (orig_idx, (tz, label))) in candidates
                .iter()
                .enumerate()
                .skip(scroll)
                .take(list_h)
                .enumerate()
            {
                let row_y = y + vis_i as u16;
                let is_sel = orig_idx == sel;
                let is_primary = same_timezone(*tz, cur_primary);
                let is_secondary = cur_secondary.is_some_and(|s| same_timezone(*tz, s));

                let num_hint = if self.filter.is_empty() && orig_idx < 9 {
                    format!("[{}] ", orig_idx + 1)
                } else {
                    "    ".to_string()
                };
                let marker = if is_sel { " ▶ " } else { "   " };
                let label_disp = format!("{:<28}", truncate_display(label, 28));
                let preview = format_tz_live_preview(*tz);
                let preview_disp = format!("{:<18}", truncate_display(&preview, 18));

                let tag = match self.target {
                    TimezoneTarget::Primary => {
                        if is_primary {
                            "(active)"
                        } else if is_secondary {
                            "(2nd)"
                        } else {
                            ""
                        }
                    }
                    TimezoneTarget::Secondary => {
                        if is_secondary {
                            "(2nd)"
                        } else if is_primary {
                            "(primary)"
                        } else {
                            ""
                        }
                    }
                };

                let row_style = if is_sel {
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(border_color)
                        .add_modifier(Modifier::BOLD)
                } else if (self.target == TimezoneTarget::Primary && is_primary)
                    || (self.target == TimezoneTarget::Secondary && is_secondary)
                {
                    Style::default()
                        .fg(theme::MOCHA_GREEN)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::text_style()
                };

                if is_sel {
                    for x in inner.x..inner.x + inner.width {
                        buf[(x, row_y)].set_symbol(" ").set_style(row_style);
                    }
                }

                let row_text = format!("{marker}{num_hint}{label_disp} {preview_disp} {tag}");
                buf.set_line(
                    inner.x,
                    row_y,
                    &Line::from(Span::styled(row_text, row_style)),
                    inner.width,
                );
            }
        }

        // Bottom hints
        let mut hints = vec![
            Span::styled(" j/k", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Move  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("/", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Filter  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("Enter", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Apply  ", theme::key_label_style().bg(Color::Reset)),
        ];
        if self.target == TimezoneTarget::Secondary {
            hints.push(Span::styled("c", theme::key_hint_style().bg(Color::Reset)));
            hints.push(Span::styled(
                " Clear  ",
                theme::key_label_style().bg(Color::Reset),
            ));
        } else if calendar_tz.is_some() {
            hints.push(Span::styled("g", theme::key_hint_style().bg(Color::Reset)));
            hints.push(Span::styled(
                " Google TZ  ",
                theme::key_label_style().bg(Color::Reset),
            ));
        }
        hints.push(Span::styled(
            "Esc",
            theme::key_hint_style().bg(Color::Reset),
        ));
        hints.push(Span::styled(
            " Close",
            theme::key_label_style().bg(Color::Reset),
        ));
        buf.set_line(inner.x, footer_y, &Line::from(hints), inner.width);
    }
}

// ---------------------------------------------------------------------------
// Meeting Start Alert Modal (`86×24`, BLUE border)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct MeetingStartAlertModal {
    pub open: bool,
    pub event_id: Option<String>,
    pub scroll: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingStartAlertAction {
    None,
    JoinMeet,
    OpenMap,
    OpenLinks,
    Snooze5m,
    Dismiss,
    Rsvp(RsvpStatus),
    OpenRecurringRsvp,
}

impl MeetingStartAlertModal {
    pub fn open_for(&mut self, event_id: String) {
        self.open = true;
        self.event_id = Some(event_id);
        self.scroll = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.event_id = None;
        self.scroll = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> MeetingStartAlertAction {
        if !self.open {
            return MeetingStartAlertAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => {
                self.close();
                MeetingStartAlertAction::JoinMeet
            }
            KeyCode::Char('M') => MeetingStartAlertAction::OpenMap,
            KeyCode::Char('O') => {
                self.close();
                MeetingStartAlertAction::OpenLinks
            }
            KeyCode::Char('m') => {
                self.close();
                MeetingStartAlertAction::Rsvp(RsvpStatus::Tentative)
            }
            KeyCode::Char('n') => {
                self.close();
                MeetingStartAlertAction::Rsvp(RsvpStatus::Declined)
            }
            KeyCode::Char('r') => {
                self.close();
                MeetingStartAlertAction::OpenRecurringRsvp
            }
            KeyCode::Char('s') => {
                self.close();
                MeetingStartAlertAction::Snooze5m
            }
            KeyCode::Esc | KeyCode::Char('x') | KeyCode::Char('q') => {
                self.close();
                MeetingStartAlertAction::Dismiss
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1);
                MeetingStartAlertAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
                MeetingStartAlertAction::None
            }
            KeyCode::Char('d') if ctrl => {
                self.scroll = self.scroll.saturating_add(8);
                MeetingStartAlertAction::None
            }
            KeyCode::Char('u') if ctrl => {
                self.scroll = self.scroll.saturating_sub(8);
                MeetingStartAlertAction::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(10);
                MeetingStartAlertAction::None
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(10);
                MeetingStartAlertAction::None
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.scroll = 0;
                MeetingStartAlertAction::None
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.scroll = usize::MAX / 2;
                MeetingStartAlertAction::None
            }
            _ => MeetingStartAlertAction::None,
        }
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        event: &CalendarEvent,
        is_conflict: bool,
        hyperlinks: &mut HyperlinkRegistry,
    ) {
        if !self.open || area.width < 32 || area.height < 12 {
            return;
        }
        let popup = centered_fixed_rect(
            86.min(area.width.saturating_sub(2)),
            24.min(area.height.saturating_sub(2)),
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

        let block = Block::default()
            .title(Span::styled(
                format!(" {} Meeting Starting ", icons::BELL),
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

        if inner.width < 12 || inner.height < 5 {
            return;
        }

        let timing_badge = format_alert_timing_badge(event);
        let body_h = inner.height.saturating_sub(1);
        let body_rect = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), body_h);
        let footer_rect = Rect::new(
            inner.x + 1,
            inner.y + body_h,
            inner.width.saturating_sub(2),
            1,
        );

        let lines =
            build_event_detail_lines(event, is_conflict, Some(&timing_badge), true, hyperlinks);
        let max_scroll = lines.len().saturating_sub(usize::from(body_h));
        self.scroll = self.scroll.min(max_scroll);

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((self.scroll as u16, 0))
            .style(theme::modal_bg_style())
            .render(body_rect, buf);

        let hint_line = Line::from(vec![
            Span::styled("y/Enter", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Join  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("s", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Snooze 5m  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("m", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Maybe  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("n", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Decline  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("r", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Scope  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("M", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Map  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("O", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Links  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("Esc/x", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Dismiss", theme::key_label_style().bg(Color::Reset)),
        ]);
        buf.set_line(footer_rect.x, footer_rect.y, &hint_line, footer_rect.width);
    }
}

fn format_alert_timing_badge(event: &CalendarEvent) -> String {
    let Some(start) = event.start_local() else {
        return "Starting right now".to_string();
    };
    let diff_secs = (start - now_local()).num_seconds();
    if diff_secs >= 60 {
        let mins = (diff_secs + 30) / 60;
        format!("Starts in {mins} min")
    } else if diff_secs > -60 {
        "Starting right now".to_string()
    } else {
        let mins = (-diff_secs + 30) / 60;
        format!("Started {mins} min ago")
    }
}

// ---------------------------------------------------------------------------
// Help Modal Builder
// ---------------------------------------------------------------------------

pub fn build_help_modal() -> HelpModal {
    HelpModal::new(vec![
        HelpSection::new(
            "Navigation",
            vec![
                HelpEntry::new("h / l / ← / →", "Move day (or prev/next day in Schedule)"),
                HelpEntry::new(
                    "j / k / ↑ / ↓",
                    "Move event (Grid/Schedule) or ±7 days (Month/Year)",
                ),
                HelpEntry::new("[ / ]", "Cycle events on selected day (Month / Year)"),
                HelpEntry::new("{ / }", "Jump ±1 month in Year view"),
                HelpEntry::new("< / >", "Jump previous / next period (week / month / year)"),
                HelpEntry::new("t", "Jump to Today and scroll to current time"),
                HelpEntry::new(
                    "g / G",
                    "Jump to start / end of day, month, year, or schedule",
                ),
                HelpEntry::new(
                    "Ctrl-d / Ctrl-u",
                    "Scroll grid half-page or ±10 events in Schedule",
                ),
                HelpEntry::new(
                    "+ / -",
                    "Zoom grid density (2/4/6) or Cozy/Compact in Schedule",
                ),
            ],
        ),
        HelpSection::new(
            "Views & Timezones",
            vec![
                HelpEntry::new(
                    "v",
                    "Open View Picker (d Day, w Week, m Month, y Year, s Schedule, f 4 Days)",
                ),
                HelpEntry::new(
                    "W",
                    "Toggle 5-day workweek / 7-day full week (Week & Month)",
                ),
                HelpEntry::new("D", "Toggle showing declined events"),
                HelpEntry::new("z / Z", "Pick Primary / Secondary timezone (dual gutter)"),
                HelpEntry::new("Tab / u", "Jump to next event needing RSVP"),
                HelpEntry::new(
                    "/",
                    "Filter visible events by search query (Enter keep, Esc clear)",
                ),
            ],
        ),
        HelpSection::new(
            "Events, Authoring & Scheduling",
            vec![
                HelpEntry::new("q", "Natural-language Quick Command planner (via agy -p)"),
                HelpEntry::new(
                    "a / A / X",
                    "Create event / recurring event / Out of Office",
                ),
                HelpEntry::new(
                    "e / E",
                    "Edit selected event in modal / directly in $EDITOR",
                ),
                HelpEntry::new("d", "Delete selected event (or recurring series)"),
                HelpEntry::new(
                    "y / m / n / r",
                    "RSVP Yes / Maybe / No / RSVP with note & scope",
                ),
                HelpEntry::new("f", "Interactive Move / Find-Time mode (/freeBusy)"),
                HelpEntry::new("w", "Set Working Location (Home / Office / Custom)"),
                HelpEntry::new("Enter / o", "Open Details (or drill Month→Day, Year→Month)"),
                HelpEntry::new("J / M / O", "Join Meet / Open Google Maps / Link Picker"),
                HelpEntry::new(
                    "s / x / N",
                    "Snooze 5m / Dismiss banner / Manual alert modal",
                ),
            ],
        ),
        HelpSection::new(
            "Sync & App",
            vec![
                HelpEntry::new("R", "Force refresh calendar & year overview from Google"),
                HelpEntry::new("L", "Open Google OAuth Sign-In wizard"),
                HelpEntry::new("?", "Toggle this Help modal"),
                HelpEntry::new("Esc / Q", "Open Exit / Restart modal"),
            ],
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timezone_modal_filters_and_prioritizes_parse_tz() {
        let _tz_lock = crate::models::tz_test_guard();
        let mut modal = TimezoneModalState::default();
        modal.open_for(TimezoneTarget::Primary, Some(chrono_tz::Asia::Tokyo));
        let presets = modal.candidates(Some(chrono_tz::Asia::Tokyo));
        assert!(presets.len() >= TIMEZONE_PRESETS.len());

        modal.filter = "HKT".to_string();
        let filtered = modal.candidates(None);
        assert!(!filtered.is_empty());
        assert_eq!(filtered[0].0, chrono_tz::Asia::Hong_Kong);

        modal.filter = "zurich".to_string();
        let filtered_z = modal.candidates(None);
        assert!(filtered_z
            .iter()
            .any(|(tz, _)| *tz == chrono_tz::Europe::Zurich));
    }
}
