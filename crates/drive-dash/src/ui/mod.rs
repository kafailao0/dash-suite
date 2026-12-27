//! Yazi-style Miller-column UI, header tabs, breadcrumbs, login wizard, and floating modals.

pub mod columns;
pub mod login;
pub mod modals;

use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::model::{format_size, DriveAbout, DriveRoot, SortOrder};

/// Clickable hit-test regions captured during rendering for mouse support.
#[derive(Debug, Clone, Default)]
pub struct LayoutMetrics {
    pub root_tab_rects: Vec<(DriveRoot, Rect)>,
    pub parent_col: Option<Rect>,
    pub current_col: Rect,
    pub preview_col: Option<Rect>,
    pub preview_image_rect: Option<Rect>,
    pub current_list_top_y: u16,
    pub current_list_rows: usize,
}

/// Active clipboard mode (`y` yank/copy or `x` cut/move).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardMode {
    Yank,
    Cut,
}

/// Data rendered in the top persistent root bar and breadcrumb row.
pub struct HeaderState<'a> {
    pub active_root: DriveRoot,
    pub breadcrumbs: &'a [String],
    pub search_query: Option<&'a str>,
    pub local_filter: &'a str,
    pub clipboard_count: usize,
    pub clipboard_mode: Option<ClipboardMode>,
    pub sort: SortOrder,
    pub active_tasks: usize,
    pub about: Option<&'a DriveAbout>,
    pub offline: bool,
}

/// Render Row 0 (persistent root tabs + right-aligned account/quota/tasks) and
/// Row 1 (breadcrumb path + active filter/search/clipboard/sort indicators).
pub fn render_header(
    area: Rect,
    buf: &mut Buffer,
    state: &HeaderState<'_>,
) -> Vec<(DriveRoot, Rect)> {
    let mut tab_rects = Vec::new();
    if area.width < 10 || area.height == 0 {
        return tab_rects;
    }

    // Clear header area with transparent base style
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    // Row 0: Persistent root tabs
    let row0 = area.y;
    let mut x = area.x + 1;
    let right_limit = area.x + area.width;

    for root in DriveRoot::ALL {
        let num = root.index() + 1;
        let active = root == state.active_root && state.search_query.is_none();
        let text = format!(" {num} {} ", root.label());
        let w = text.width() as u16;
        if x + w > right_limit {
            break;
        }
        let style = if active {
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(theme::TINT_ACTIVE_TAB_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset)
        };
        buf.set_line(x, row0, &Line::from(Span::styled(text, style)), w);
        tab_rects.push((root, Rect::new(x, row0, w, 1)));
        x = x.saturating_add(w + 1);
    }

    // Right side of Row 0: active tasks badge + offline badge + storage quota / email
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if state.active_tasks > 0 {
        right_spans.push(Span::styled(
            format!(
                " 󰇚 {} task{} ",
                state.active_tasks,
                if state.active_tasks == 1 { "" } else { "s" }
            ),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if state.offline {
        right_spans.push(Span::styled(
            " OFFLINE ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(about) = state.about {
        if let (Some(used), Some(limit)) = (about.storage_usage, about.storage_limit) {
            if limit > 0 {
                right_spans.push(Span::styled(
                    format!(" {}/{} ", format_size(used), format_size(limit)),
                    Style::default().fg(theme::MOCHA_OVERLAY1).bg(Color::Reset),
                ));
            }
        }
        if !about.user_email.is_empty() {
            right_spans.push(Span::styled(
                format!(" {} ", about.user_email),
                Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
            ));
        }
    }

    if !right_spans.is_empty() {
        let right_line = Line::from(right_spans);
        let rw = right_line.width() as u16;
        if x + rw < right_limit {
            buf.set_line(right_limit.saturating_sub(rw), row0, &right_line, rw);
        }
    }

    // Row 1: Breadcrumb bar + filter/clipboard/sort pills
    if area.height >= 2 {
        let row1 = area.y + 1;
        let mut left_spans: Vec<Span<'static>> = vec![Span::raw(" ")];

        if let Some(q) = state.search_query {
            left_spans.push(Span::styled(
                "Search",
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ));
            left_spans.push(Span::styled(" › ", theme::dim_style()));
            left_spans.push(Span::styled(
                format!("\"{q}\""),
                Style::default().fg(theme::MOCHA_TEXT).bg(Color::Reset),
            ));
        } else {
            for (idx, seg) in state.breadcrumbs.iter().enumerate() {
                if idx > 0 {
                    left_spans.push(Span::styled(" › ", theme::dim_style()));
                }
                let is_last = idx + 1 == state.breadcrumbs.len();
                let seg_style = if is_last {
                    Style::default()
                        .fg(theme::MOCHA_TEXT)
                        .bg(Color::Reset)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset)
                };
                left_spans.push(Span::styled(seg.clone(), seg_style));
            }
        }

        if !state.local_filter.is_empty() {
            left_spans.push(Span::raw("  "));
            left_spans.push(Span::styled(
                format!("filter: {}", state.local_filter),
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ));
        }

        // Right-aligned badges on Row 1: clipboard + sort
        let mut r1_spans: Vec<Span<'static>> = Vec::new();
        if state.clipboard_count > 0 {
            if let Some(mode) = state.clipboard_mode {
                let (verb, color) = match mode {
                    ClipboardMode::Yank => ("yanked", theme::MOCHA_GREEN),
                    ClipboardMode::Cut => ("cut", theme::MOCHA_PEACH),
                };
                r1_spans.push(Span::styled(
                    format!("[{} {}] ", state.clipboard_count, verb),
                    Style::default()
                        .fg(color)
                        .bg(Color::Reset)
                        .add_modifier(Modifier::BOLD),
                ));
            }
        }
        let arrow = if state.sort.reverse { "↑" } else { "↓" };
        r1_spans.push(Span::styled(
            format!("sort:{}{} ", state.sort.key.label().to_lowercase(), arrow),
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
        ));

        let r1_line = Line::from(r1_spans);
        let r1_w = r1_line.width() as u16;
        let left_budget = area.width.saturating_sub(r1_w + 2);
        let left_line = Line::from(left_spans);
        buf.set_line(area.x, row1, &left_line, left_budget);
        if r1_w < area.width {
            buf.set_line(area.x + area.width - r1_w, row1, &r1_line, r1_w);
        }
    }

    // Row 2 (if height >= 3): subtle horizontal rule
    if area.height >= 3 {
        let row2 = area.y + 2;
        let rule_style = Style::default().fg(theme::MOCHA_SURFACE1).bg(Color::Reset);
        for x in area.x..area.x + area.width {
            buf[(x, row2)].set_symbol("─").set_style(rule_style);
        }
    }

    tab_rects
}

/// Truncate a UTF-8 string to fit within `max_width` display columns (CJK-safe).
pub fn truncate_to_width(s: &str, max_width: usize) -> String {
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
