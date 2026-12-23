//! Shared transparent Login modal TUI components for `dash-suite` applications
//! (e.g., `gmail-dash` and `keep-dash`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::footer::SPINNER_FRAMES;
use crate::modals::centered_fixed_rect;
use crate::terminal::HyperlinkRegistry;
use crate::theme;
use crate::vi_input::{ViInput, ViMode};

/// Reusable text field for login forms, wrapping a single-line [`ViInput`].
#[derive(Debug, Clone)]
pub struct LoginField {
    pub label: String,
    pub placeholder: String,
    pub masked: bool,
    pub revealed: bool,
    input: ViInput,
}

impl LoginField {
    /// Create a new unmasked `LoginField` starting in [`ViMode::Insert`].
    pub fn new(label: impl Into<String>, placeholder: impl Into<String>) -> Self {
        let placeholder = placeholder.into();
        let input = ViInput::new(false, ViMode::Insert).with_placeholder(placeholder.clone());
        Self {
            label: label.into(),
            placeholder,
            masked: false,
            revealed: false,
            input,
        }
    }

    /// Builder method to mark this field as masked (e.g., Client Secret or token).
    pub fn masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    /// Current raw field value.
    pub fn value(&self) -> &str {
        self.input.lines().first().map(String::as_str).unwrap_or("")
    }

    /// Replace the field value and move cursor to the end in Insert mode.
    pub fn set_value(&mut self, value: &str) {
        self.input.set_text(value);
        // Keep cursor ready at end of text when editing
        let len = self.value().chars().count();
        self.input.set_mode(ViMode::Insert);
        for _ in 0..len {
            let _ = self.input.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Right,
                crossterm::event::KeyModifiers::NONE,
            ));
        }
    }

    /// Toggle whether a masked field is revealed in cleartext.
    pub fn toggle_reveal(&mut self) {
        self.revealed = !self.revealed;
    }

    /// Insert pasted text at the current cursor position.
    pub fn insert_str(&mut self, text: &str) {
        self.input.insert_str(text);
    }

    /// Mutable access to the underlying [`ViInput`].
    pub fn input_mut(&mut self) -> &mut ViInput {
        &mut self.input
    }

    /// Immutable access to the underlying [`ViInput`].
    pub fn input(&self) -> &ViInput {
        &self.input
    }

    /// Rendered value (`•` bullets when `masked && !revealed`, otherwise raw value).
    pub fn display_value(&self) -> String {
        if self.masked && !self.revealed {
            "•".repeat(self.value().chars().count())
        } else {
            self.value().to_string()
        }
    }
}

/// A numbered/bulleted setup instruction line with an optional clickable OSC 8 hyperlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginGuideLine {
    pub prefix: String,
    pub link_label: Option<String>,
    pub link_url: Option<String>,
    pub suffix: String,
}

impl LoginGuideLine {
    /// Plain instruction line with no hyperlink.
    pub fn text(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            link_label: None,
            link_url: None,
            suffix: String::new(),
        }
    }

    /// Instruction line containing a clickable OSC 8 hyperlink.
    pub fn with_link(
        prefix: impl Into<String>,
        link_label: impl Into<String>,
        link_url: impl Into<String>,
        suffix: impl Into<String>,
    ) -> Self {
        Self {
            prefix: prefix.into(),
            link_label: Some(link_label.into()),
            link_url: Some(link_url.into()),
            suffix: suffix.into(),
        }
    }
}

/// Declarative specification for rendering a shared transparent Login modal.
#[derive(Debug, Clone)]
pub struct LoginModalSpec<'a> {
    pub title: &'a str,
    pub subtitle: Option<&'a str>,
    pub guide_lines: &'a [LoginGuideLine],
    pub fields: &'a [LoginField],
    pub focused_field: Option<usize>,
    pub extra_lines: &'a [Line<'static>],
    pub status: Option<&'a str>,
    pub busy: bool,
    pub spinner_idx: usize,
    pub error: Option<&'a str>,
    pub hints: &'a [(&'a str, &'a str)],
}

/// Render a centered, transparent (`Clear` + `Color::Reset`) login modal.
///
/// - Registers any OSC 8 links in `spec.guide_lines` into `hyperlinks`.
/// - Renders focused/unfocused [`LoginField`] rows with `▸ ` indicator and masked/revealed values.
/// - Returns the screen `(x, y)` terminal cursor coordinates for `spec.focused_field`, if any.
pub fn render_login_modal(
    area: Rect,
    buf: &mut Buffer,
    spec: &LoginModalSpec<'_>,
    hyperlinks: &mut HyperlinkRegistry,
) -> Option<(u16, u16)> {
    if area.width < 24 || area.height < 8 {
        return None;
    }

    let modal_w = area.width.saturating_sub(4).clamp(24, 78);
    let inner_w = usize::from(modal_w.saturating_sub(4)); // 2 border + 2 horizontal pad

    // Compute exact required content height so there is zero clipping.
    let mut content_rows: usize = 0;
    if spec.subtitle.is_some() {
        content_rows += 2; // subtitle + blank line
    }
    if !spec.guide_lines.is_empty() {
        content_rows += spec.guide_lines.len() + 1; // lines + trailing spacer
    }
    if !spec.fields.is_empty() {
        // Each field: label row + input row + blank spacer (except last can share)
        content_rows += spec.fields.len() * 3;
    }
    if !spec.extra_lines.is_empty() {
        content_rows += spec.extra_lines.len() + 1;
    }
    if spec.status.is_some() {
        content_rows += 1;
    }
    if let Some(err) = spec.error {
        let err_lines = wrap_plain_text(err, inner_w.max(1)).len().max(1);
        content_rows += err_lines + 1;
    }
    if !spec.hints.is_empty() {
        content_rows += 2; // blank separator + hints row
    }

    // +2 for top/bottom rounded border
    let desired_h = (content_rows + 2).max(8) as u16;
    let modal_h = desired_h.min(area.height.saturating_sub(2)).max(8);

    let popup = centered_fixed_rect(modal_w, modal_h, area);
    Clear.render(popup, buf);

    // Ensure every cell in the popup has transparent Reset background.
    for y in popup.y..popup.y + popup.height {
        for x in popup.x..popup.x + popup.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(theme::modal_bg_style());
        }
    }

    let block = Block::default()
        .title(Span::styled(
            spec.title,
            Style::default()
                .fg(theme::MOCHA_MAUVE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::MOCHA_LAVENDER).bg(Color::Reset))
        .style(theme::modal_bg_style());
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width < 4 || inner.height < 2 {
        return None;
    }

    let pad_x = inner.x + 1;
    let text_w = inner.width.saturating_sub(2);
    let text_w_usize = usize::from(text_w);
    let hints_y = if !spec.hints.is_empty() {
        Some(inner.y + inner.height - 1)
    } else {
        None
    };
    let body_bottom = hints_y.unwrap_or(inner.y + inner.height);

    let mut y = inner.y;
    let mut cursor_pos: Option<(u16, u16)> = None;

    // 1. Subtitle
    if let Some(subtitle) = spec.subtitle {
        if y < body_bottom {
            let line = Line::from(Span::styled(
                truncate_to_width(subtitle, text_w_usize),
                theme::subtext_style().bg(Color::Reset),
            ));
            buf.set_line(pad_x, y, &line, text_w);
            y = y.saturating_add(2);
        }
    }

    // 2. Guide lines (with clickable OSC 8 links)
    if !spec.guide_lines.is_empty() {
        for guide in spec.guide_lines {
            if y >= body_bottom {
                break;
            }
            let mut spans: Vec<Span<'_>> = Vec::new();
            if !guide.prefix.is_empty() {
                spans.push(Span::styled(
                    guide.prefix.as_str(),
                    theme::text_style().bg(Color::Reset),
                ));
            }
            if let (Some(label), Some(url)) = (&guide.link_label, &guide.link_url) {
                let tag = hyperlinks.register(url.as_str());
                spans.push(Span::styled(
                    label.as_str(),
                    theme::link_style().bg(Color::Reset).underline_color(tag),
                ));
            }
            if !guide.suffix.is_empty() {
                spans.push(Span::styled(
                    guide.suffix.as_str(),
                    theme::subtext_style().bg(Color::Reset),
                ));
            }
            let line = Line::from(spans);
            buf.set_line(pad_x, y, &line, text_w);
            y = y.saturating_add(1);
        }
        y = y.saturating_add(1);
    }

    // 3. Input fields
    for (idx, field) in spec.fields.iter().enumerate() {
        if y + 1 >= body_bottom {
            break;
        }
        let is_focused = spec.focused_field == Some(idx);

        // Label row
        let indicator = if is_focused { "▸ " } else { "  " };
        let indicator_style = if is_focused {
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::muted_style().bg(Color::Reset)
        };
        let label_style = if is_focused {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::subtext_style().bg(Color::Reset)
        };
        let mut label_spans = vec![
            Span::styled(indicator, indicator_style),
            Span::styled(field.label.as_str(), label_style),
        ];
        if field.masked {
            let mask_hint = if field.revealed {
                " (visible)"
            } else {
                " (masked)"
            };
            label_spans.push(Span::styled(mask_hint, theme::dim_style().bg(Color::Reset)));
        }
        buf.set_line(pad_x, y, &Line::from(label_spans), text_w);
        y = y.saturating_add(1);

        // Value row (indented by 2 cols, transparent background with subtle bracket chrome)
        let box_x = pad_x + 2;
        let box_w = text_w.saturating_sub(2);
        let box_w_usize = usize::from(box_w);
        if box_w_usize >= 4 {
            let bracket_style = if is_focused {
                Style::default().fg(theme::MOCHA_LAVENDER).bg(Color::Reset)
            } else {
                Style::default().fg(theme::MOCHA_SURFACE2).bg(Color::Reset)
            };
            let inner_field_w = box_w_usize.saturating_sub(4); // "[ " + text + " ]"
            let display = field.display_value();
            let raw_cursor_col = field.input().cursor().1;

            let (visible_text, cursor_offset) = if display.is_empty() {
                (String::new(), 0usize)
            } else {
                slice_for_viewport(&display, raw_cursor_col, inner_field_w)
            };

            let (content_span, pad_len) = if display.is_empty() {
                let ph = truncate_to_width(&field.placeholder, inner_field_w);
                let pad = inner_field_w.saturating_sub(ph.width());
                (Span::styled(ph, theme::dim_style().bg(Color::Reset)), pad)
            } else {
                let pad = inner_field_w.saturating_sub(visible_text.width());
                (
                    Span::styled(visible_text, theme::text_style().bg(Color::Reset)),
                    pad,
                )
            };

            let row_line = Line::from(vec![
                Span::styled("│ ", bracket_style),
                content_span,
                Span::styled(" ".repeat(pad_len), theme::modal_bg_style()),
                Span::styled(" │", bracket_style),
            ]);
            buf.set_line(box_x, y, &row_line, box_w);

            if is_focused {
                let cx =
                    box_x + 2 + (cursor_offset as u16).min(inner_field_w.saturating_sub(1) as u16);
                cursor_pos = Some((cx, y));
            }
        }

        y = y.saturating_add(2);
    }

    // 4. Extra custom lines (e.g. scope toggles, clickable OAuth link)
    if !spec.extra_lines.is_empty() {
        for extra in spec.extra_lines {
            if y >= body_bottom {
                break;
            }
            buf.set_line(pad_x, y, extra, text_w);
            y = y.saturating_add(1);
        }
        y = y.saturating_add(1);
    }

    // 5. Status line (with optional braille spinner)
    if let Some(status) = spec.status {
        if y < body_bottom {
            let line = if spec.busy {
                let frame = SPINNER_FRAMES[spec.spinner_idx % SPINNER_FRAMES.len()];
                Line::from(vec![
                    Span::styled(format!("{frame} "), theme::info_style().bg(Color::Reset)),
                    Span::styled(
                        truncate_to_width(status, text_w_usize.saturating_sub(2)),
                        theme::info_style().bg(Color::Reset),
                    ),
                ])
            } else {
                Line::from(Span::styled(
                    truncate_to_width(status, text_w_usize),
                    theme::info_style().bg(Color::Reset),
                ))
            };
            buf.set_line(pad_x, y, &line, text_w);
            y = y.saturating_add(1);
        }
    }

    // 6. Error message
    if let Some(err) = spec.error {
        for err_line in wrap_plain_text(err, text_w_usize.max(1)) {
            if y >= body_bottom {
                break;
            }
            let line = Line::from(Span::styled(
                err_line,
                theme::error_style().bg(Color::Reset),
            ));
            buf.set_line(pad_x, y, &line, text_w);
            y = y.saturating_add(1);
        }
    }

    // 7. Bottom key hints (bold Peach keys, Subtext0 labels, two spaces apart, no pipes)
    if let Some(hy) = hints_y {
        let mut hint_spans: Vec<Span<'_>> = Vec::new();
        let mut used = 0usize;
        for (idx, (key, label)) in spec.hints.iter().enumerate() {
            let entry_w = key.width() + 1 + label.width();
            let sep_w = if idx == 0 { 0 } else { 2 };
            if used + sep_w + entry_w > text_w_usize {
                break;
            }
            if idx > 0 {
                hint_spans.push(Span::styled("  ", theme::modal_bg_style()));
            }
            hint_spans.push(Span::styled(*key, theme::key_hint_style().bg(Color::Reset)));
            hint_spans.push(Span::styled(" ", theme::modal_bg_style()));
            hint_spans.push(Span::styled(
                *label,
                theme::key_label_style().bg(Color::Reset),
            ));
            used += sep_w + entry_w;
        }
        buf.set_line(pad_x, hy, &Line::from(hint_spans), text_w);
    }

    cursor_pos
}

/// Slice `display` horizontally so `cursor_char_idx` remains visible inside `max_width` columns.
/// Returns `(visible_slice, cursor_column_offset)`.
fn slice_for_viewport(display: &str, cursor_char_idx: usize, max_width: usize) -> (String, usize) {
    if max_width == 0 {
        return (String::new(), 0);
    }
    let chars: Vec<char> = display.chars().collect();
    let clamped_cursor = cursor_char_idx.min(chars.len());

    // Calculate column position of cursor
    let cursor_col: usize = chars[..clamped_cursor]
        .iter()
        .map(|c| c.width().unwrap_or(1))
        .sum();

    let scroll_col = if cursor_col >= max_width {
        cursor_col - max_width + 1
    } else {
        0
    };

    let mut out = String::new();
    let mut col = 0usize;
    let mut visible_w = 0usize;
    for ch in chars {
        let cw = ch.width().unwrap_or(1);
        if col + cw <= scroll_col {
            col += cw;
            continue;
        }
        if visible_w + cw > max_width {
            break;
        }
        out.push(ch);
        col += cw;
        visible_w += cw;
    }

    (out, cursor_col.saturating_sub(scroll_col))
}

fn truncate_to_width(s: &str, max_width: usize) -> String {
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

fn wrap_plain_text(s: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(1);
    let mut out = Vec::new();
    for raw_line in s.split('\n') {
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_w = 0usize;
        for word in raw_line.split_whitespace() {
            let ww = word.width();
            if current.is_empty() {
                if ww <= max_width {
                    current.push_str(word);
                    current_w = ww;
                } else {
                    out.push(truncate_to_width(word, max_width));
                }
            } else if current_w + 1 + ww <= max_width {
                current.push(' ');
                current.push_str(word);
                current_w += 1 + ww;
            } else {
                out.push(current);
                current = if ww <= max_width {
                    current_w = ww;
                    word.to_string()
                } else {
                    current_w = max_width;
                    truncate_to_width(word, max_width)
                };
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_field_masks_and_reveals_cleanly() {
        let mut field = LoginField::new("Client Secret", "paste secret").masked(true);
        field.insert_str("s3cr3t");
        assert_eq!(field.value(), "s3cr3t");
        assert_eq!(field.display_value(), "••••••");

        field.toggle_reveal();
        assert!(field.revealed);
        assert_eq!(field.display_value(), "s3cr3t");

        field.toggle_reveal();
        assert!(!field.revealed);
        assert_eq!(field.display_value(), "••••••");
    }

    #[test]
    fn render_login_modal_is_transparent_registers_links_and_returns_cursor() {
        let area = Rect::new(0, 0, 84, 24);
        let mut buf = Buffer::empty(area);
        let mut hyperlinks = HyperlinkRegistry::new();

        let guides = vec![LoginGuideLine::with_link(
            "1. Open ",
            "Google Cloud Credentials",
            "https://console.cloud.google.com/apis/credentials",
            " to create a Desktop OAuth client.",
        )];

        let mut f1 = LoginField::new("Client ID", "12345.apps.googleusercontent.com");
        f1.insert_str("my-client-id");
        let f2 = LoginField::new("Client Secret", "GOCSPX-...").masked(true);
        let fields = vec![f1, f2];

        let hints = vec![("Enter", "Continue"), ("Tab", "Next"), ("Esc", "Close")];
        let spec = LoginModalSpec {
            title: " Gmail Sign-In — Step 1 of 2: Credentials ",
            subtitle: Some("Configure your Google OAuth 2.0 credentials."),
            guide_lines: &guides,
            fields: &fields,
            focused_field: Some(0),
            extra_lines: &[],
            status: Some("Waiting for input"),
            busy: true,
            spinner_idx: 2,
            error: None,
            hints: &hints,
        };

        let cursor = render_login_modal(area, &mut buf, &spec, &mut hyperlinks);

        // Cursor must be returned for focused field 0
        let (cx, cy) = cursor.expect("expected cursor position for focused field");
        assert!(cx > area.x && cx < area.x + area.width);
        assert!(cy > area.y && cy < area.y + area.height);

        // OSC 8 guide link must be registered
        assert_eq!(
            hyperlinks.urls(),
            &["https://console.cloud.google.com/apis/credentials".to_string()]
        );

        // Every cell inside the rendered area must have transparent Color::Reset background
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                assert_eq!(
                    buf[(x, y)].bg,
                    Color::Reset,
                    "non-transparent bg at ({x}, {y})"
                );
            }
        }
    }
}
