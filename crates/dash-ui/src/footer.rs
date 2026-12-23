//! 2-Row Dynamic Footer widget with status bar, animated spinner, toasts, and context-sensitive hints.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use crate::theme;

/// Braille spinner frames used while syncing.
pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Severity level for transient footer toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// Transient status/error toast displayed in Row 1 of the footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub message: String,
    pub level: ToastLevel,
    pub created_at: Instant,
    pub ttl: Duration,
}

impl Toast {
    /// Create a toast with an explicit TTL.
    pub fn new(message: impl Into<String>, level: ToastLevel, ttl: Duration) -> Self {
        Self {
            message: message.into(),
            level,
            created_at: Instant::now(),
            ttl,
        }
    }

    /// Create an info toast (default 4s TTL).
    pub fn info(message: impl Into<String>) -> Self {
        Self::new(message, ToastLevel::Info, Duration::from_secs(4))
    }

    /// Create a success toast (default 3s TTL).
    pub fn success(message: impl Into<String>) -> Self {
        Self::new(message, ToastLevel::Success, Duration::from_secs(3))
    }

    /// Create a warning toast (default 5s TTL).
    pub fn warning(message: impl Into<String>) -> Self {
        Self::new(message, ToastLevel::Warning, Duration::from_secs(5))
    }

    /// Create an error toast (default 6s TTL).
    pub fn error(message: impl Into<String>) -> Self {
        Self::new(message, ToastLevel::Error, Duration::from_secs(6))
    }

    /// Check whether this toast has expired at `now`.
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) >= self.ttl
    }

    /// Check whether this toast has expired as of `Instant::now()`.
    pub fn is_expired_now(&self) -> bool {
        self.is_expired(Instant::now())
    }

    /// Style corresponding to the toast's severity level.
    pub fn style(&self) -> Style {
        match self.level {
            ToastLevel::Info => theme::info_style(),
            ToastLevel::Success => theme::success_style(),
            ToastLevel::Warning => theme::warning_style(),
            ToastLevel::Error => theme::error_style(),
        }
    }
}

/// A single context-sensitive key hint rendered in Row 2 of the footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHint {
    pub key: Cow<'static, str>,
    pub label: Cow<'static, str>,
    pub enabled: bool,
}

impl KeyHint {
    /// Create a key hint with explicit `enabled` state.
    pub fn new(
        key: impl Into<Cow<'static, str>>,
        label: impl Into<Cow<'static, str>>,
        enabled: bool,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            enabled,
        }
    }

    /// Create an enabled key hint.
    pub fn enabled(key: impl Into<Cow<'static, str>>, label: impl Into<Cow<'static, str>>) -> Self {
        Self::new(key, label, true)
    }

    /// Create a disabled key hint (will be omitted from rendering).
    pub fn disabled(
        key: impl Into<Cow<'static, str>>,
        label: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self::new(key, label, false)
    }

    /// Display width of `"{key} {label}"` in terminal columns.
    pub fn display_width(&self) -> usize {
        self.key.width() + 1 + self.label.width()
    }
}

/// Data model for the 2-Row Dynamic Footer.
#[derive(Debug, Clone)]
pub struct FooterModel {
    /// Whether a background sync is currently active.
    pub syncing: bool,
    /// Monotonic tick counter used to animate the braille spinner.
    pub spinner_tick: usize,
    /// Optional custom syncing text (defaults to `"Syncing..."`).
    pub sync_label: Option<String>,
    /// View / count summary (e.g. `"Primary · 42 threads (5 unread)"`).
    pub summary: String,
    /// Number of currently selected items; rendered only when `> 0`.
    pub selected_count: usize,
    /// Optional transient toast; hidden automatically once expired.
    pub toast: Option<Toast>,
    /// Context-sensitive navigation hints (only `enabled == true` are rendered).
    pub hints: Vec<KeyHint>,
    /// Right-pinned help hint (defaults to `? Help`).
    pub help_hint: KeyHint,
}

impl Default for FooterModel {
    fn default() -> Self {
        Self {
            syncing: false,
            spinner_tick: 0,
            sync_label: None,
            summary: String::new(),
            selected_count: 0,
            toast: None,
            hints: Vec::new(),
            help_hint: KeyHint::enabled("?", "Help"),
        }
    }
}

impl FooterModel {
    /// Advance the spinner animation by one frame.
    pub fn tick_spinner(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    /// Clear the toast if its TTL has elapsed.
    pub fn prune_expired_toast(&mut self) {
        if self.toast.as_ref().is_some_and(Toast::is_expired_now) {
            self.toast = None;
        }
    }

    /// Return the active (non-expired) toast, if any.
    pub fn active_toast(&self) -> Option<&Toast> {
        self.toast.as_ref().filter(|t| !t.is_expired_now())
    }
}

/// 2-Row Dynamic Footer widget.
///
/// - **Row 1 (status bar)**: animated braille spinner while syncing or `✔ Ready`,
///   view/count summary, selection count when non-empty, and transient toast.
/// - **Row 2 (navigation bar)**: 100% context-sensitive enabled `KeyHint` entries
///   separated by two spaces (bold Peach keys, Subtext0 labels, no mode pills or
///   `│` dividers), truncating left-to-right at terminal width while keeping
///   `? Help` pinned to the right.
pub struct DynamicFooter<'a> {
    model: &'a FooterModel,
}

impl<'a> DynamicFooter<'a> {
    pub fn new(model: &'a FooterModel) -> Self {
        Self { model }
    }
}

/// Select the enabled hints that fit within `width` columns while reserving space
/// for the right-pinned `help_hint` (separated by at least two spaces when both
/// left hints and help hint are shown).
///
/// Returns `(visible_left_hints, show_help_hint)`.
pub fn layout_nav_hints<'a>(
    hints: &'a [KeyHint],
    help_hint: &KeyHint,
    width: usize,
) -> (Vec<&'a KeyHint>, bool) {
    if width == 0 {
        return (Vec::new(), false);
    }

    let help_w = if help_hint.enabled {
        help_hint.display_width()
    } else {
        0
    };
    let show_help = help_hint.enabled && help_w <= width;

    // Reserve space for the right-pinned help hint + 2 spaces gap when left hints exist.
    let max_left_width = if show_help {
        width.saturating_sub(help_w + 2)
    } else {
        width
    };

    let mut visible = Vec::new();
    let mut used = 0usize;

    for hint in hints.iter().filter(|h| h.enabled) {
        let entry_w = hint.display_width();
        let needed = if visible.is_empty() {
            entry_w
        } else {
            2 + entry_w
        };
        if used + needed <= max_left_width {
            visible.push(hint);
            used += needed;
        } else {
            break;
        }
    }

    (visible, show_help)
}

impl Widget for DynamicFooter<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        // Clear area with transparent base style
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
            }
        }

        // Row 1: Status bar
        self.render_status_row(Rect::new(area.x, area.y, area.width, 1), buf);

        // Row 2: Navigation bar
        if area.height >= 2 {
            self.render_nav_row(Rect::new(area.x, area.y + 1, area.width, 1), buf);
        }
    }
}

impl DynamicFooter<'_> {
    fn render_status_row(&self, area: Rect, buf: &mut Buffer) {
        let mut left_spans: Vec<Span<'_>> = Vec::new();

        if self.model.syncing {
            let frame = SPINNER_FRAMES[self.model.spinner_tick % SPINNER_FRAMES.len()];
            let label = self.model.sync_label.as_deref().unwrap_or("Syncing...");
            left_spans.push(Span::styled(
                format!("{frame} {label}"),
                theme::info_style(),
            ));
        } else {
            left_spans.push(Span::styled("✔ Ready", theme::success_style()));
        }

        if !self.model.summary.is_empty() {
            left_spans.push(Span::raw("  "));
            left_spans.push(Span::styled(
                self.model.summary.as_str(),
                theme::subtext_style(),
            ));
        }

        if self.model.selected_count > 0 {
            left_spans.push(Span::raw("  "));
            left_spans.push(Span::styled(
                format!("{} selected", self.model.selected_count),
                theme::success_style(),
            ));
        }

        let left_line = Line::from(left_spans);
        let left_width = left_line.width();

        // Render left status segments
        buf.set_line(area.x, area.y, &left_line, area.width);

        // Render active toast right-aligned if space allows
        if let Some(toast) = self.model.active_toast() {
            let toast_w = toast.message.width();
            let max_w = usize::from(area.width);
            if toast_w > 0 && max_w > left_width + 2 {
                let avail = max_w - left_width - 2;
                let display_msg = truncate_to_width(&toast.message, avail);
                let msg_w = display_msg.width();
                let start_x = area.x + area.width.saturating_sub(msg_w as u16);
                let toast_line = Line::from(Span::styled(display_msg, toast.style()));
                buf.set_line(start_x, area.y, &toast_line, msg_w as u16);
            }
        }
    }

    fn render_nav_row(&self, area: Rect, buf: &mut Buffer) {
        let width = usize::from(area.width);
        let (visible, show_help) =
            layout_nav_hints(&self.model.hints, &self.model.help_hint, width);

        let mut left_spans: Vec<Span<'_>> = Vec::new();
        for (idx, hint) in visible.iter().enumerate() {
            if idx > 0 {
                left_spans.push(Span::raw("  "));
            }
            left_spans.push(Span::styled(hint.key.as_ref(), theme::key_hint_style()));
            left_spans.push(Span::raw(" "));
            left_spans.push(Span::styled(hint.label.as_ref(), theme::key_label_style()));
        }

        let left_line = Line::from(left_spans);
        buf.set_line(area.x, area.y, &left_line, area.width);

        if show_help {
            let help = &self.model.help_hint;
            let help_w = help.display_width() as u16;
            let start_x = area.x + area.width.saturating_sub(help_w);
            let help_line = Line::from(vec![
                Span::styled(help.key.as_ref(), theme::key_hint_style()),
                Span::raw(" "),
                Span::styled(help.label.as_ref(), theme::key_label_style()),
            ]);
            buf.set_line(start_x, area.y, &help_line, help_w);
        }
    }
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
        let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + ch_w > target {
            break;
        }
        out.push(ch);
        used += ch_w;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_text(buf: &Buffer, y: u16) -> String {
        let area = buf.area;
        let mut s = String::new();
        for x in area.x..area.x + area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s
    }

    #[test]
    fn filters_disabled_hints_and_pins_help_right() {
        let model = FooterModel {
            syncing: false,
            summary: "Primary · 12 threads".to_string(),
            selected_count: 2,
            hints: vec![
                KeyHint::enabled("j/k", "Move"),
                KeyHint::disabled("e", "Archive"),
                KeyHint::enabled("c", "Compose"),
                KeyHint::disabled("u", "Undo"),
                KeyHint::enabled("r", "Reply"),
            ],
            ..Default::default()
        };

        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 2));
        DynamicFooter::new(&model).render(buf.area, &mut buf);

        let row1 = row_text(&buf, 0);
        assert!(row1.contains("✔ Ready"));
        assert!(row1.contains("Primary · 12 threads"));
        assert!(row1.contains("2 selected"));

        let row2 = row_text(&buf, 1);
        assert!(row2.starts_with("j/k Move  c Compose  r Reply"));
        assert!(!row2.contains("Archive"));
        assert!(!row2.contains("Undo"));
        assert!(!row2.contains('│'));
        assert!(!row2.contains("NORMAL"));
        assert!(row2.ends_with("? Help"));
    }

    #[test]
    fn truncates_hints_left_to_right_while_preserving_pinned_help() {
        let hints = vec![
            KeyHint::enabled("j/k", "Move"),   // 8
            KeyHint::enabled("Enter", "Open"), // 10 (+2 = 20)
            KeyHint::enabled("e", "Archive"),  // 9 (+2 = 31)
            KeyHint::enabled("c", "Compose"),  // 9 (+2 = 42)
        ];
        let help = KeyHint::enabled("?", "Help"); // 6 (+2 gap = 8 reserved)

        // Width 30 -> 22 columns for left hints -> fits "j/k Move" (8) + "  " (2) + "Enter Open" (10) = 20
        let (visible, show_help) = layout_nav_hints(&hints, &help, 30);
        assert!(show_help);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].key, "j/k");
        assert_eq!(visible[1].key, "Enter");

        // Render and verify `? Help` is pinned at the right edge
        let model = FooterModel {
            hints,
            help_hint: help,
            ..Default::default()
        };
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 2));
        DynamicFooter::new(&model).render(buf.area, &mut buf);
        let row2 = row_text(&buf, 1);
        assert!(row2.starts_with("j/k Move  Enter Open"));
        assert!(!row2.contains("Archive"));
        assert!(row2.ends_with("? Help"));
    }

    #[test]
    fn spinner_renders_when_syncing_and_toast_expires() {
        let expired_toast = Toast {
            message: "Old toast".to_string(),
            level: ToastLevel::Info,
            created_at: Instant::now() - Duration::from_secs(10),
            ttl: Duration::from_secs(1),
        };
        let mut model = FooterModel {
            syncing: true,
            spinner_tick: 3,
            toast: Some(expired_toast),
            ..Default::default()
        };

        let mut buf = Buffer::empty(Rect::new(0, 0, 50, 2));
        DynamicFooter::new(&model).render(buf.area, &mut buf);
        let row1 = row_text(&buf, 0);
        assert!(row1.contains(SPINNER_FRAMES[3]));
        assert!(!row1.contains("Old toast"));

        model.toast = Some(Toast::error("Sync failed"));
        let mut buf2 = Buffer::empty(Rect::new(0, 0, 50, 2));
        DynamicFooter::new(&model).render(buf2.area, &mut buf2);
        let row1_b = row_text(&buf2, 0);
        assert!(row1_b.contains("Sync failed"));
    }
}
