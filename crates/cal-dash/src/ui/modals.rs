//! Floating modals for `cal-dash`: EventDetailsPopup, ViewPicker, ApiErrorModal, and Help builder.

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
use crate::models::{format_rrule_human, CalendarEvent, CalendarView, RsvpStatus};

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
            KeyCode::Char('O') => EventDetailsAction::OpenWebLink,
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

        let lines = build_event_detail_lines(event, is_conflict, hyperlinks);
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
            Span::styled(" Web  ", theme::key_label_style().bg(Color::Reset)),
            Span::styled("Esc/Enter", theme::key_hint_style().bg(Color::Reset)),
            Span::styled(" Close", theme::key_label_style().bg(Color::Reset)),
        ]);
        buf.set_line(footer_rect.x, footer_rect.y, &hint_line, footer_rect.width);
    }
}

fn build_event_detail_lines(
    event: &CalendarEvent,
    is_conflict: bool,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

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
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", icons::MEET),
                Style::default().fg(theme::MOCHA_GREEN),
            ),
            Span::styled(label, theme::link_style().underline_color(tag)),
            Span::styled("  [J Join]", theme::muted_style()),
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
// Help Modal Builder
// ---------------------------------------------------------------------------

pub fn build_help_modal() -> HelpModal {
    HelpModal::new(vec![
        HelpSection::new(
            "Navigation",
            vec![
                HelpEntry::new("h / l / ← / →", "Move to previous / next day"),
                HelpEntry::new("j / k / ↑ / ↓", "Select next / previous event on day"),
                HelpEntry::new(
                    "< / >",
                    "Jump to previous / next period (week / day / 4-day)",
                ),
                HelpEntry::new("t", "Jump to Today and scroll to current time"),
                HelpEntry::new("g / G", "Scroll time grid to top (00:00) / bottom"),
                HelpEntry::new("Ctrl-d / Ctrl-u", "Scroll time grid down / up half page"),
                HelpEntry::new("+ / -", "Zoom time grid density (2 / 4 / 6 rows per hour)"),
            ],
        ),
        HelpSection::new(
            "Views & Display",
            vec![
                HelpEntry::new(
                    "v",
                    "Open View Picker (d Day, w Week, m Month, y Year, s Schedule, f 4 Days)",
                ),
                HelpEntry::new("W", "Toggle 5-day workweek / 7-day full week"),
                HelpEntry::new("D", "Toggle showing declined events"),
                HelpEntry::new("Tab / u", "Jump to next event needing RSVP"),
                HelpEntry::new(
                    "/",
                    "Filter visible events by search query (Enter keep, Esc clear)",
                ),
            ],
        ),
        HelpSection::new(
            "Events & Links",
            vec![
                HelpEntry::new("Enter / o", "Open scrollable Event Details popup"),
                HelpEntry::new("J", "Open Google Meet / video link for selected event"),
                HelpEntry::new("M", "Open Google Maps for selected event location"),
                HelpEntry::new("O", "Open selected event in Google Calendar web"),
            ],
        ),
        HelpSection::new(
            "Sync & App",
            vec![
                HelpEntry::new("R", "Force refresh calendar from Google"),
                HelpEntry::new("L", "Open Google OAuth Sign-In wizard"),
                HelpEntry::new("?", "Toggle this Help modal"),
                HelpEntry::new("Esc / q", "Open Exit / Restart modal"),
            ],
        ),
    ])
}
