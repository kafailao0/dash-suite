//! Screen 1 — Full-Width Inbox List (Nerd Font powerline tab bar, transparent teaser & email cards,
//! date dividers, 1-Row / 2-Row / Card layouts, smooth line-based block scrolling).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local};
use dash_ui::footer::KeyHint;
use dash_ui::theme;
use dash_ui::vi_input::ViInput;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::TabConfig;
use crate::docs_card::parse_docs_card;
use crate::gmail::{AttachmentMeta, Label, Thread};
use crate::ics::{is_calendar_event_ended, parse_calendar_notification, CalendarEventKind};
use crate::state::LayoutMode;
use crate::ui::{
    date_group_for_ms, fit_width, format_bytes, format_participants, format_smart_timestamp,
    powerline_pill, truncate_width, user_label_names, DateGroup,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeaserPreview {
    pub sender: String,
    pub subject: String,
    pub snippet: String,
    pub internal_date_ms: i64,
    pub msg_count: usize,
    pub has_draft: bool,
    pub is_starred: bool,
    pub user_labels: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum InboxItem {
    Teaser {
        id: String,
        target_tab: String,
        unread_count: usize,
        previews: Vec<TeaserPreview>,
    },
    Thread(String),
}

#[derive(Debug, Clone)]
pub struct InboxViewState {
    pub cursor: usize,
    pub scroll: usize,
    pub selected_threads: HashSet<String>,
    pub local_filter_active: bool,
    pub local_filter_input: ViInput,
    pub local_filter_query: String,
    pub local_filter_include_quotes: bool,
    pub nl_search_mode: bool,
    pub server_search_query: Option<String>,
    pub server_search_thread_ids: Vec<String>,
}

impl Default for InboxViewState {
    fn default() -> Self {
        Self {
            cursor: 0,
            scroll: 0,
            selected_threads: HashSet::new(),
            local_filter_active: false,
            local_filter_input: ViInput::single_line()
                .with_placeholder("Filter sender, subject, body... (A-q toggle quotes)"),
            local_filter_query: String::new(),
            local_filter_include_quotes: false,
            nl_search_mode: false,
            server_search_query: None,
            server_search_thread_ids: Vec::new(),
        }
    }
}

pub struct InboxRenderContext<'a> {
    pub tabs: &'a [TabConfig],
    pub active_tab: usize,
    pub tab_unread_counts: &'a [usize],
    pub items: &'a [InboxItem],
    pub threads: &'a HashMap<String, Thread>,
    pub labels: &'a [Label],
    pub layout: LayoutMode,
    pub unread_only: bool,
    pub syncing: bool,
    pub loading_more: bool,
    pub cursor_visible: bool,
    pub state: &'a mut InboxViewState,
}

/// Nerd Font icon for a Gmail tab name/label.
pub fn tab_icon(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "primary" => "󰇰",
        "updates" => "󰂚",
        "forums" => "󰀈",
        "social" => "󰀉",
        "promotions" => "󰓹",
        "starred" => "",
        "sent" => "󰑊",
        "drafts" => "󰏫",
        _ => "󰓹",
    }
}

fn category_accent_color(name: &str) -> Color {
    match name.to_ascii_lowercase().as_str() {
        "updates" => theme::MOCHA_PEACH,
        "forums" => theme::MOCHA_MAUVE,
        "social" => theme::MOCHA_SKY,
        "promotions" => theme::MOCHA_GREEN,
        _ => theme::MOCHA_TEAL,
    }
}

/// Build context-sensitive footer hints for Screen 1 (Inbox List).
#[allow(clippy::too_many_arguments)]
pub fn inbox_footer_hints(
    focused_item: Option<&InboxItem>,
    selected_count: usize,
    can_undo: bool,
    unread_only: bool,
    layout: LayoutMode,
    has_filter: bool,
    is_authenticated: bool,
) -> Vec<KeyHint> {
    let is_teaser = matches!(focused_item, Some(InboxItem::Teaser { .. }));
    let is_thread = matches!(focused_item, Some(InboxItem::Thread(_)));

    vec![
        KeyHint::new("L", "Login", !is_authenticated),
        KeyHint::enabled("j/k", "Move"),
        KeyHint::new(
            "↵",
            if is_teaser { "Switch Tab" } else { "Open" },
            is_teaser || is_thread,
        ),
        KeyHint::new("D", "Dismiss", is_teaser),
        KeyHint::enabled("n", "Compose"),
        KeyHint::enabled("q", "✦ AI"),
        KeyHint::new("r", "Reply", is_thread),
        KeyHint::new("A", "Archive", is_thread || selected_count > 0),
        KeyHint::new("*", "Star", is_thread || selected_count > 0),
        KeyHint::new("m", "Read/Unread", is_thread || selected_count > 0),
        KeyHint::new("c", "Category", is_thread || selected_count > 0),
        KeyHint::new("C", "Labels", is_thread || selected_count > 0),
        KeyHint::new("#", "Trash", is_thread || selected_count > 0),
        KeyHint::new("U", "Undo", can_undo),
        KeyHint::enabled("v", layout.label()),
        KeyHint::enabled("f", if unread_only { "All" } else { "Unread" }),
        KeyHint::enabled("/", "Filter"),
        KeyHint::enabled("S", "Search"),
        KeyHint::new("Esc", "Clear", has_filter || selected_count > 0),
    ]
}

/// Render Screen 1 (Inbox List) into `area`. Returns optional cursor `(x, y)` if local filter is active.
pub fn render_inbox(
    area: Rect,
    buf: &mut Buffer,
    ctx: &mut InboxRenderContext<'_>,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }

    let filter_bar_h = if ctx.state.local_filter_active { 1 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(filter_bar_h),
            Constraint::Min(1),
        ])
        .split(area);

    render_tab_bar(chunks[0], buf, ctx);

    let mut cursor_pos = None;
    if ctx.state.local_filter_active {
        let bar = chunks[1];
        if ctx.state.nl_search_mode {
            let badge = " ✦ NL: ";
            let badge_w = badge.width() as u16;
            buf.set_line(
                bar.x,
                bar.y,
                &Line::from(Span::styled(
                    badge,
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_MAUVE)
                        .add_modifier(Modifier::BOLD),
                )),
                badge_w,
            );
            let hint = " [Tab Query Mode · ↵ Search] ";
            let hint_w = hint.width() as u16;
            let input_area = Rect::new(
                bar.x + badge_w + 1,
                bar.y,
                bar.width.saturating_sub(badge_w + 1 + hint_w),
                1,
            );
            cursor_pos = ctx.state.local_filter_input.render(input_area, buf, true);
            if hint_w < bar.width {
                buf.set_line(
                    bar.x + bar.width - hint_w,
                    bar.y,
                    &Line::from(Span::styled(hint, theme::muted_style())),
                    hint_w,
                );
            }
        } else {
            let prompt = " / ";
            buf.set_line(
                bar.x,
                bar.y,
                &Line::from(Span::styled(prompt, theme::key_hint_style())),
                prompt.len() as u16,
            );
            let qbadge = if ctx.state.local_filter_include_quotes {
                " [+quotes · Tab ✦ NL Mode] "
            } else {
                " [no-quotes · Tab ✦ NL Mode] "
            };
            let qb_w = qbadge.width() as u16;
            let input_area = Rect::new(
                bar.x + prompt.len() as u16,
                bar.y,
                bar.width.saturating_sub(prompt.len() as u16 + qb_w),
                1,
            );
            cursor_pos = ctx.state.local_filter_input.render(input_area, buf, true);
            if qb_w < bar.width {
                buf.set_line(
                    bar.x + bar.width - qb_w,
                    bar.y,
                    &Line::from(Span::styled(qbadge, theme::muted_style())),
                    qb_w,
                );
            }
        }
    }

    render_list(chunks[2], buf, ctx);
    cursor_pos
}

fn render_tab_bar(area: Rect, buf: &mut Buffer, ctx: &InboxRenderContext<'_>) {
    for x in area.x..area.x + area.width {
        buf[(x, area.y)]
            .set_symbol(" ")
            .set_style(theme::base_style());
    }

    // Inline status pills immediately following the tabs
    let mut status_spans: Vec<Span<'static>> = Vec::new();
    if ctx.unread_only {
        status_spans.push(Span::raw(" "));
        status_spans.push(Span::styled(
            "  Unread Only ",
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(theme::MOCHA_SURFACE0)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(ref sq) = ctx.state.server_search_query {
        status_spans.push(Span::raw(" "));
        status_spans.push(Span::styled(
            format!("  S: {} ", truncate_width(sq, 22)),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(theme::MOCHA_SURFACE0)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if !ctx.state.local_filter_query.is_empty() {
        status_spans.push(Span::raw(" "));
        status_spans.push(Span::styled(
            format!("  /{} ", truncate_width(&ctx.state.local_filter_query, 18)),
            Style::default()
                .fg(theme::MOCHA_PEACH)
                .bg(theme::MOCHA_SURFACE0)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let status_w: usize = status_spans.iter().map(|s| s.content.width()).sum();

    // Estimate full tab width to decide whether inactive tabs should compact
    let full_tabs_w: usize = 4 + ctx
        .tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| {
            let count = ctx.tab_unread_counts.get(i).copied().unwrap_or(0);
            let c_str = if count > 0 {
                format!(" ({count})")
            } else {
                String::new()
            };
            format!(" {} {} {}{} ", i + 1, tab_icon(&tab.name), tab.name, c_str).width() + 1
        })
        .sum::<usize>();
    let compact_inactive = full_tabs_w + status_w + 2 > usize::from(area.width);

    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        " 󰇮 ",
        Style::default()
            .fg(theme::MOCHA_MAUVE)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD),
    )];

    for (idx, tab) in ctx.tabs.iter().enumerate() {
        let count = ctx.tab_unread_counts.get(idx).copied().unwrap_or(0);
        let icon = tab_icon(&tab.name);
        let count_str = if count > 0 {
            format!(" ({count})")
        } else {
            String::new()
        };
        let is_active = idx == ctx.active_tab && ctx.state.server_search_query.is_none();

        if is_active {
            spans.push(Span::raw(" "));
            let pill_text = format!("{} {} {}{}", idx + 1, icon, tab.name, count_str);
            spans.extend(powerline_pill(
                pill_text,
                theme::MOCHA_CRUST,
                theme::MOCHA_BLUE,
            ));
            spans.push(Span::raw(" "));
        } else {
            let label = if compact_inactive {
                format!(" {} {}{} ", idx + 1, icon, count_str)
            } else {
                format!(" {} {} {}{} ", idx + 1, icon, tab.name, count_str)
            };
            let style = if count > 0 {
                Style::default().fg(theme::MOCHA_TEXT).bg(Color::Reset)
            } else {
                Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset)
            };
            spans.push(Span::styled(label, style));
        }
    }

    spans.extend(status_spans);
    let line = Line::from(spans);
    buf.set_line(area.x, area.y, &line, area.width);
}

/// Compute smooth line-based scroll top with scrolloff so the focused block `(start, end)` stays visible.
pub fn compute_block_scroll_top(
    current_scroll: usize,
    block_start: usize,
    block_end: usize,
    viewport_h: usize,
    total_lines: usize,
    scrolloff: usize,
) -> usize {
    if viewport_h == 0 || total_lines <= viewport_h {
        return 0;
    }
    let max_scroll = total_lines.saturating_sub(viewport_h);
    let mut scroll = current_scroll.min(max_scroll);
    let off = scrolloff.min(viewport_h / 4);

    if block_start < scroll.saturating_add(off) {
        scroll = block_start.saturating_sub(off);
    } else if block_end > scroll + viewport_h.saturating_sub(off) {
        scroll = block_end.saturating_sub(viewport_h.saturating_sub(off));
    }
    scroll.min(max_scroll)
}

fn render_list(area: Rect, buf: &mut Buffer, ctx: &mut InboxRenderContext<'_>) {
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    if ctx.items.is_empty() {
        let msg = if ctx.state.server_search_query.is_some() {
            "No threads matched your Gmail search. Press Esc to return."
        } else if !ctx.state.local_filter_query.is_empty() || ctx.unread_only {
            "No threads match the active filter. Press Esc or f to clear."
        } else {
            "No messages in this tab. Press R to sync."
        };
        buf.set_line(
            area.x + 2,
            area.y + 1,
            &Line::from(Span::styled(msg, theme::muted_style())),
            area.width.saturating_sub(4),
        );
        return;
    }

    if ctx.state.cursor >= ctx.items.len() {
        ctx.state.cursor = ctx.items.len().saturating_sub(1);
    }

    let now = Local::now();
    let width = usize::from(area.width);
    let show_select_col = !ctx.state.selected_threads.is_empty();

    let mut all_lines: Vec<Line<'static>> = Vec::new();
    let mut item_ranges: Vec<(usize, usize)> = Vec::with_capacity(ctx.items.len());
    let mut last_group: Option<DateGroup> = None;
    let mut prev_was_two_row_in_group = false;

    for (idx, item) in ctx.items.iter().enumerate() {
        let focused = idx == ctx.state.cursor;
        match item {
            InboxItem::Teaser {
                target_tab,
                unread_count,
                previews,
                ..
            } => {
                prev_was_two_row_in_group = false;
                let start = all_lines.len();
                build_teaser_card_lines(
                    &mut all_lines,
                    width,
                    target_tab,
                    *unread_count,
                    previews,
                    focused,
                    ctx.cursor_visible,
                    now,
                );
                item_ranges.push((start, all_lines.len()));
            }
            InboxItem::Thread(tid) => {
                if let Some(thread) = ctx.threads.get(tid) {
                    let grp = date_group_for_ms(thread.latest_internal_date_ms(), now);
                    if last_group != Some(grp) {
                        all_lines.push(build_date_divider_line(width, grp));
                        last_group = Some(grp);
                        prev_was_two_row_in_group = false;
                    } else if ctx.layout == LayoutMode::TwoRow && prev_was_two_row_in_group {
                        // Thin separator between adjacent 2-Row threads within the same date group
                        all_lines.push(Line::from(Span::styled(
                            format!(" {}", "─".repeat(width.saturating_sub(2))),
                            Style::default().fg(theme::MOCHA_SURFACE1).bg(Color::Reset),
                        )));
                    }

                    let selected = ctx.state.selected_threads.contains(&thread.id);
                    let start = all_lines.len();
                    match ctx.layout {
                        LayoutMode::OneRow => {
                            all_lines.push(build_thread_one_row_line(
                                width,
                                thread,
                                ctx.labels,
                                focused,
                                selected,
                                show_select_col,
                                ctx.cursor_visible,
                                now,
                            ));
                        }
                        LayoutMode::TwoRow => {
                            build_thread_two_row_lines(
                                &mut all_lines,
                                width,
                                thread,
                                ctx.labels,
                                focused,
                                selected,
                                show_select_col,
                                ctx.cursor_visible,
                                now,
                            );
                            prev_was_two_row_in_group = true;
                        }
                        LayoutMode::Card => {
                            build_thread_card_lines(
                                &mut all_lines,
                                width,
                                thread,
                                ctx.labels,
                                focused,
                                selected,
                                show_select_col,
                                ctx.cursor_visible,
                                now,
                            );
                        }
                    }
                    item_ranges.push((start, all_lines.len()));
                } else {
                    item_ranges.push((all_lines.len(), all_lines.len()));
                }
            }
        }
    }

    if ctx.loading_more {
        all_lines.push(Line::from(Span::styled(
            "  Loading older threads...",
            theme::info_style().add_modifier(Modifier::ITALIC),
        )));
    }

    // Smooth line-based block scroll tracking
    let (focus_start, focus_end) = item_ranges.get(ctx.state.cursor).copied().unwrap_or((0, 0));
    ctx.state.scroll = compute_block_scroll_top(
        ctx.state.scroll,
        focus_start,
        focus_end,
        usize::from(area.height),
        all_lines.len(),
        2,
    );

    let filter_q = ctx.state.local_filter_query.trim();
    for (row_offset, line) in all_lines
        .iter()
        .skip(ctx.state.scroll)
        .take(usize::from(area.height))
        .enumerate()
    {
        let y = area.y + row_offset as u16;
        buf.set_line(area.x, y, line, area.width);
        if !filter_q.is_empty() {
            highlight_query_in_rect(buf, Rect::new(area.x, y, area.width, 1), filter_q);
        }
    }
}

fn highlight_query_in_rect(buf: &mut Buffer, rect: Rect, query: &str) {
    let needle = query.to_ascii_lowercase();
    if needle.is_empty() {
        return;
    }
    let needle_chars: Vec<char> = needle.chars().collect();
    let nlen = needle_chars.len();

    for y in rect.y..rect.y + rect.height {
        let mut row_cells: Vec<(u16, char)> = Vec::new();
        for x in rect.x..rect.x + rect.width {
            let sym = buf[(x, y)].symbol();
            if let Some(ch) = sym.chars().next() {
                row_cells.push((x, ch.to_ascii_lowercase()));
            }
        }
        if row_cells.len() < nlen {
            continue;
        }
        let mut i = 0;
        while i + nlen <= row_cells.len() {
            if row_cells[i..i + nlen]
                .iter()
                .zip(needle_chars.iter())
                .all(|((_, a), b)| a == b)
            {
                for &(cx, _) in &row_cells[i..i + nlen] {
                    let cell = &mut buf[(cx, y)];
                    cell.set_bg(theme::TINT_HIGHLIGHT_BG);
                    cell.set_fg(theme::MOCHA_YELLOW);
                    cell.modifier.insert(Modifier::BOLD);
                }
                i += nlen;
            } else {
                i += 1;
            }
        }
    }
}

fn build_date_divider_line(width: usize, group: DateGroup) -> Line<'static> {
    let label = format!(" {} ", group.label());
    let rest_w = width.saturating_sub(3 + label.width());
    Line::from(vec![
        Span::styled(
            " ──",
            Style::default().fg(theme::MOCHA_SURFACE2).bg(Color::Reset),
        ),
        Span::styled(
            label,
            Style::default()
                .fg(theme::MOCHA_SUBTEXT0)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "─".repeat(rest_w),
            Style::default().fg(theme::MOCHA_SURFACE2).bg(Color::Reset),
        ),
    ])
}

#[allow(clippy::too_many_arguments)]
fn build_teaser_card_lines(
    out: &mut Vec<Line<'static>>,
    width: usize,
    target_tab: &str,
    unread_count: usize,
    previews: &[TeaserPreview],
    focused: bool,
    cursor_visible: bool,
    now: DateTime<Local>,
) {
    if width < 16 {
        return;
    }
    let inner_w = width.saturating_sub(4); // "│ " + content + " │"
    let border_color = if focused {
        theme::MOCHA_BLUE
    } else {
        theme::MOCHA_SURFACE2
    };
    let bstyle = Style::default().fg(border_color).bg(Color::Reset);
    let accent = category_accent_color(target_tab);
    let icon = tab_icon(target_tab);

    // Top border: ╭─ ▶ {icon} {tab_name}  {N} new ─── +{rem} more ─╮
    let mut top_spans: Vec<Span<'static>> = Vec::new();
    if focused {
        top_spans.push(Span::styled("╭─ ", bstyle));
        let marker = if cursor_visible { "▶ " } else { "  " };
        top_spans.push(Span::styled(
            marker,
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        top_spans.push(Span::styled("╭─── ", bstyle));
    }

    top_spans.push(Span::styled(
        format!("{icon} {target_tab}  "),
        Style::default()
            .fg(accent)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD),
    ));
    top_spans.extend(powerline_pill(
        format!("{unread_count} new"),
        theme::MOCHA_CRUST,
        accent,
    ));

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if unread_count > previews.len() {
        let rem = unread_count - previews.len();
        right_spans.push(Span::styled(
            format!(" +{rem} more "),
            Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset),
        ));
    }
    right_spans.push(Span::styled("─╮", bstyle));

    let left_w: usize = top_spans.iter().map(|s| s.content.width()).sum();
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
    let fill_w = width.saturating_sub(left_w + right_w);
    if fill_w > 0 {
        top_spans.push(Span::styled(
            format!(" {}", "─".repeat(fill_w.saturating_sub(1))),
            bstyle,
        ));
    }
    top_spans.extend(right_spans);
    out.push(Line::from(top_spans));

    // Interior rows: │  <Sender>  <Subject> — <snippet>   [badges] <ts> │
    for preview in previews.iter().take(3) {
        let ts = format_smart_timestamp(preview.internal_date_ms, now);
        let mut right_r: Vec<Span<'static>> = Vec::new();
        if preview.has_draft {
            right_r.extend(powerline_pill(
                "Draft",
                theme::MOCHA_CRUST,
                theme::MOCHA_YELLOW,
            ));
            right_r.push(Span::raw(" "));
        }
        if preview.is_starred {
            right_r.push(Span::styled(
                " ",
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        for lbl in preview.user_labels.iter().take(2) {
            right_r.extend(powerline_pill(
                truncate_width(lbl, 14),
                theme::MOCHA_TEXT,
                theme::MOCHA_SURFACE1,
            ));
            right_r.push(Span::raw(" "));
        }
        right_r.push(Span::styled(
            ts,
            Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset),
        ));
        let right_rw: usize = right_r.iter().map(|s| s.content.width()).sum();

        let count_str = if preview.msg_count > 1 {
            format!(" ({})", preview.msg_count)
        } else {
            String::new()
        };
        let sender_col_w = 24usize.min(inner_w / 4);
        let sender_fitted = fit_width(
            &preview.sender,
            sender_col_w.saturating_sub(count_str.width()),
        );

        let mut row_spans: Vec<Span<'static>> = vec![
            Span::styled("│ ", bstyle),
            Span::styled(
                " ",
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sender_fitted,
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                count_str,
                Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
            ),
            Span::raw("  "),
        ];

        let used_left: usize = row_spans
            .iter()
            .skip(1) // exclude "│ "
            .map(|s| s.content.width())
            .sum();
        let middle_w = inner_w.saturating_sub(used_left + right_rw + 1);
        let subj_short = truncate_width(&preview.subject, middle_w);
        let subj_w = subj_short.width();
        row_spans.push(Span::styled(
            subj_short,
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));

        let mut content_w = used_left + subj_w;
        if middle_w > subj_w + 4 && !preview.snippet.is_empty() {
            let snip_w = middle_w - subj_w - 3;
            let snip_short = truncate_width(&preview.snippet, snip_w);
            content_w += 3 + snip_short.width();
            row_spans.push(Span::styled(
                " — ",
                Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
            ));
            row_spans.push(Span::styled(
                snip_short,
                Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
            ));
        }

        let pad = inner_w.saturating_sub(content_w + right_rw);
        if pad > 0 {
            row_spans.push(Span::raw(" ".repeat(pad)));
        }
        row_spans.extend(right_r);
        row_spans.push(Span::styled(" │", bstyle));
        out.push(Line::from(row_spans));
    }

    // Bottom border
    out.push(Line::from(Span::styled(
        format!("╰{}╯", "─".repeat(width.saturating_sub(2))),
        bstyle,
    )));
}

#[allow(clippy::too_many_arguments)]
fn build_thread_card_lines(
    out: &mut Vec<Line<'static>>,
    width: usize,
    thread: &Thread,
    labels: &[Label],
    focused: bool,
    selected: bool,
    show_select_col: bool,
    cursor_visible: bool,
    now: DateTime<Local>,
) {
    if width < 18 {
        return;
    }
    let unread = thread.is_unread();
    let starred = thread.is_starred();
    let has_draft = thread.has_draft();
    let inner_w = width.saturating_sub(4); // "│ " + content + " │"

    // 100% transparent Color::Reset bg ALWAYS (including focused!), only multi-selected uses TINT_SELECTION_BG
    let bg = if selected {
        theme::TINT_SELECTION_BG
    } else {
        Color::Reset
    };
    let border_color = if focused {
        theme::MOCHA_BLUE
    } else if selected {
        theme::MOCHA_GREEN
    } else {
        theme::MOCHA_SURFACE2
    };
    let bstyle = Style::default().fg(border_color).bg(Color::Reset);

    // Top-border-embedded header
    let mut top_spans: Vec<Span<'static>> = Vec::new();
    if focused {
        top_spans.push(Span::styled("╭─ ", bstyle));
        let marker = if cursor_visible { "▶ " } else { "  " };
        top_spans.push(Span::styled(
            marker,
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        top_spans.push(Span::styled("╭─── ", bstyle));
    }

    if show_select_col {
        top_spans.push(Span::styled(
            if selected { "● " } else { "○ " },
            Style::default()
                .fg(if selected {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_OVERLAY0
                })
                .bg(Color::Reset),
        ));
    }

    if unread {
        top_spans.push(Span::styled(
            " ",
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Build right-side header badges + timestamp before ─╮
    let ts = format_smart_timestamp(thread.latest_internal_date_ms(), now);
    let mut right_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    if has_draft {
        right_spans.extend(powerline_pill(
            "Draft",
            theme::MOCHA_CRUST,
            theme::MOCHA_YELLOW,
        ));
        right_spans.push(Span::raw(" "));
    }
    if starred {
        right_spans.push(Span::styled(
            " ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    for lbl in user_label_names(thread, labels, 2) {
        right_spans.extend(powerline_pill(
            truncate_width(&lbl, 14),
            theme::MOCHA_TEXT,
            theme::MOCHA_SURFACE1,
        ));
        right_spans.push(Span::raw(" "));
    }
    right_spans.push(Span::styled(
        ts,
        Style::default()
            .fg(if unread {
                theme::MOCHA_BLUE
            } else {
                theme::MOCHA_OVERLAY0
            })
            .bg(Color::Reset),
    ));
    right_spans.push(Span::styled(" ─╮", bstyle));

    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
    let prefix_w: usize = top_spans.iter().map(|s| s.content.width()).sum();

    let count_str = if thread.messages.len() > 1 {
        format!(" ({})", thread.messages.len())
    } else {
        String::new()
    };
    let max_sender_w = width.saturating_sub(prefix_w + right_w + count_str.width() + 3);
    let sender = truncate_width(&format_participants(thread), max_sender_w);
    let sender_style = if unread {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset)
    };
    top_spans.push(Span::styled(sender, sender_style));
    if !count_str.is_empty() {
        top_spans.push(Span::styled(
            count_str,
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
        ));
    }
    top_spans.push(Span::raw(" "));

    let left_w: usize = top_spans.iter().map(|s| s.content.width()).sum();
    let fill_w = width.saturating_sub(left_w + right_w);
    if fill_w > 0 {
        top_spans.push(Span::styled("─".repeat(fill_w), bstyle));
    }
    top_spans.extend(right_spans);
    out.push(Line::from(top_spans));

    // Line 1 inside card: Subject
    let subj_style = if unread {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
    };
    let subj_text = truncate_width(thread.subject(), inner_w);
    push_card_interior_line(
        out,
        bstyle,
        bg,
        inner_w,
        vec![Span::styled(subj_text, subj_style)],
    );

    // Lines 2-4: Smart rich preview (Calendar / Docs / 2-3 line wrapped standard preview)
    for preview_spans in build_rich_card_preview_lines(thread, inner_w, unread, bg, now) {
        push_card_interior_line(out, bstyle, bg, inner_w, preview_spans);
    }

    // Optional attachment footer line inside card
    if let Some(att_spans) = build_attachment_footer_spans(thread, inner_w, bg) {
        push_card_interior_line(out, bstyle, bg, inner_w, att_spans);
    }

    // Bottom border (zero blank gap rows between adjacent cards)
    out.push(Line::from(Span::styled(
        format!("╰{}╯", "─".repeat(width.saturating_sub(2))),
        bstyle,
    )));
}

fn push_card_interior_line(
    out: &mut Vec<Line<'static>>,
    bstyle: Style,
    bg: Color,
    inner_w: usize,
    mut content: Vec<Span<'static>>,
) {
    let used: usize = content.iter().map(|s| s.content.width()).sum();
    let pad = inner_w.saturating_sub(used);
    let mut row = Vec::with_capacity(content.len() + 3);
    row.push(Span::styled("│", bstyle));
    row.push(Span::styled(" ", Style::default().bg(bg)));
    row.append(&mut content);
    if pad > 0 {
        row.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
    row.push(Span::styled(" ", Style::default().bg(bg)));
    row.push(Span::styled("│", bstyle));
    out.push(Line::from(row));
}

fn build_rich_card_preview_lines(
    thread: &Thread,
    inner_w: usize,
    unread: bool,
    bg: Color,
    now: DateTime<Local>,
) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let preview_fg = if unread {
        theme::MOCHA_SUBTEXT0
    } else {
        theme::MOCHA_OVERLAY0
    };

    if let Some(msg) = thread.latest_message() {
        let bodies = msg.extract_bodies();

        // 1. Calendar Invite / Updated / Canceled preview
        if let Some(ev) = parse_calendar_notification(
            msg.subject(),
            bodies.html.as_deref(),
            bodies.plain.as_deref(),
            bodies.calendar_ics.as_deref(),
        ) {
            let ended = is_calendar_event_ended(&ev, now);
            let (tag_label, tag_color) = match ev.kind {
                CalendarEventKind::Invite => ("Invite", theme::MOCHA_BLUE),
                CalendarEventKind::Updated => ("Updated", theme::MOCHA_PEACH),
                CalendarEventKind::Canceled => ("Canceled", theme::MOCHA_RED),
            };
            let when = match (ev.start, ev.end) {
                (Some(s), Some(_)) if ev.all_day => s.format("%a, %b %-d").to_string(),
                (Some(s), Some(e)) => {
                    format!(
                        "{} – {}",
                        s.format("%a %b %-d %-I:%M %p"),
                        e.format("%-I:%M %p")
                    )
                }
                (Some(s), None) => s.format("%a %b %-d %-I:%M %p").to_string(),
                _ => ev.start_raw.clone().unwrap_or_default(),
            };
            let mut line1 = vec![Span::styled(
                format!(" {tag_label}"),
                Style::default()
                    .fg(if ended {
                        theme::MOCHA_OVERLAY0
                    } else {
                        tag_color
                    })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            )];
            if !when.is_empty() {
                line1.push(Span::styled(
                    format!("  {when}"),
                    Style::default().fg(preview_fg).bg(bg),
                ));
            }
            if let Some(ref loc) = ev.location {
                line1.push(Span::styled(
                    format!("  ·  {}", truncate_width(loc, inner_w / 3)),
                    Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
                ));
            } else if ev.conference_url.is_some() {
                line1.push(Span::styled(
                    "  ·  Meet",
                    Style::default().fg(theme::MOCHA_SAPPHIRE).bg(bg),
                ));
            }
            if ended {
                line1.push(Span::styled(
                    "  [Ended]",
                    Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
                ));
            } else if ev.kind != CalendarEventKind::Canceled {
                line1.push(Span::styled(
                    "  [RSVP]",
                    Style::default().fg(theme::MOCHA_TEAL).bg(bg),
                ));
            }
            rows.push(truncate_spans_to_width(line1, inner_w));
            return rows;
        }

        // 2. Google Docs / Sheets Comment preview
        if let Some(doc) = parse_docs_card(
            msg.from(),
            msg.subject(),
            bodies.html.as_deref(),
            bodies.plain.as_deref(),
        ) {
            if let Some(ref quote) = doc.quoted_passage {
                rows.push(vec![
                    Span::styled("󰈙 ", Style::default().fg(theme::MOCHA_TEAL).bg(bg)),
                    Span::styled(
                        format!("▎ “{}”", truncate_width(quote, inner_w.saturating_sub(7))),
                        Style::default()
                            .fg(theme::MOCHA_SUBTEXT0)
                            .bg(bg)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]);
            }
            if let Some(first) = doc.comments.first() {
                let combined = format!("{}: {}", first.author, first.body);
                for wl in wrap_preview_lines(&combined, inner_w, 2) {
                    rows.push(vec![Span::styled(
                        wl,
                        Style::default().fg(preview_fg).bg(bg),
                    )]);
                }
            }
            if !rows.is_empty() {
                return rows;
            }
        }
    }

    // 3. Standard email: 2-3 line word-wrapped preview (skip duplicate subject line & HR noise)
    let raw_snip = thread.snippet().trim();
    let subj_lc = thread.subject().trim().to_ascii_lowercase();
    let cleaned = if !raw_snip.is_empty() {
        raw_snip.to_string()
    } else {
        String::new()
    };
    let filtered = cleaned
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| {
            !l.chars()
                .all(|c| matches!(c, '-' | '_' | '=' | '─' | '━' | '*'))
        })
        .filter(|l| l.to_ascii_lowercase() != subj_lc)
        .collect::<Vec<_>>()
        .join(" ");

    if !filtered.is_empty() {
        for wl in wrap_preview_lines(&filtered, inner_w, 2) {
            rows.push(vec![Span::styled(
                wl,
                Style::default().fg(preview_fg).bg(bg),
            )]);
        }
    }
    rows
}

fn collect_thread_attachments(thread: &Thread) -> Vec<AttachmentMeta> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for msg in &thread.messages {
        for att in msg.extract_bodies().attachments {
            let key = format!("{}:{}", att.filename, att.size);
            if seen.insert(key) {
                out.push(att);
            }
        }
    }
    out
}

fn build_attachment_footer_spans(
    thread: &Thread,
    inner_w: usize,
    bg: Color,
) -> Option<Vec<Span<'static>>> {
    let atts = collect_thread_attachments(thread);
    if atts.is_empty() {
        return None;
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    let mut shown = 0usize;
    for att in &atts {
        let is_img = att.mime_type.starts_with("image/")
            || att.filename.to_ascii_lowercase().ends_with(".png")
            || att.filename.to_ascii_lowercase().ends_with(".jpg")
            || att.filename.to_ascii_lowercase().ends_with(".jpeg")
            || att.filename.to_ascii_lowercase().ends_with(".webp");
        let icon = if is_img { "󰋩" } else { "󰁦" };
        let chip = format!(
            "{icon} {} ({})",
            truncate_width(&att.filename, 24),
            format_bytes(att.size)
        );
        let needed = if shown == 0 {
            chip.width()
        } else {
            2 + chip.width()
        };
        if used + needed + 10 > inner_w && shown > 0 {
            break;
        }
        if shown > 0 {
            spans.push(Span::styled("  ", Style::default().bg(bg)));
            used += 2;
        }
        spans.push(Span::styled(
            chip,
            Style::default().fg(theme::MOCHA_SAPPHIRE).bg(bg),
        ));
        used += needed.min(inner_w);
        shown += 1;
    }
    if atts.len() > shown {
        spans.push(Span::styled(
            format!("  +{} more", atts.len() - shown),
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ));
    }
    Some(truncate_spans_to_width(spans, inner_w))
}

#[allow(clippy::too_many_arguments)]
fn build_thread_one_row_line(
    width: usize,
    thread: &Thread,
    labels: &[Label],
    focused: bool,
    selected: bool,
    show_select_col: bool,
    cursor_visible: bool,
    now: DateTime<Local>,
) -> Line<'static> {
    let unread = thread.is_unread();
    let starred = thread.is_starred();
    let has_draft = thread.has_draft();
    // Transparent bg even when focused; only multi-selected rows use TINT_SELECTION_BG
    let bg = if selected {
        theme::TINT_SELECTION_BG
    } else {
        Color::Reset
    };

    let mut right_spans: Vec<Span<'static>> = vec![Span::styled(" ", Style::default().bg(bg))];
    if has_draft {
        right_spans.extend(powerline_pill(
            "Draft",
            theme::MOCHA_CRUST,
            theme::MOCHA_YELLOW,
        ));
        right_spans.push(Span::styled(" ", Style::default().bg(bg)));
    }
    if starred {
        right_spans.push(Span::styled(
            " ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    for lbl in user_label_names(thread, labels, 2) {
        right_spans.extend(powerline_pill(
            truncate_width(&lbl, 12),
            theme::MOCHA_TEXT,
            theme::MOCHA_SURFACE1,
        ));
        right_spans.push(Span::styled(" ", Style::default().bg(bg)));
    }
    let ts = format_smart_timestamp(thread.latest_internal_date_ms(), now);
    right_spans.push(Span::styled(
        format!("{ts} "),
        Style::default()
            .fg(if unread {
                theme::MOCHA_BLUE
            } else {
                theme::MOCHA_OVERLAY0
            })
            .bg(bg),
    ));
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();

    let marker = if focused && cursor_visible {
        "▶ "
    } else {
        "  "
    };
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        marker,
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )];

    if show_select_col {
        spans.push(Span::styled(
            if selected { "● " } else { "○ " },
            Style::default()
                .fg(if selected {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_OVERLAY0
                })
                .bg(bg),
        ));
    }

    spans.push(Span::styled(
        if unread { " " } else { "  " },
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    ));

    let count_str = if thread.messages.len() > 1 {
        format!(" ({})", thread.messages.len())
    } else {
        String::new()
    };
    let sender_col_w = 22usize.min(width / 4);
    let sender_fitted = fit_width(
        &format_participants(thread),
        sender_col_w.saturating_sub(count_str.width()),
    );
    spans.push(Span::styled(
        sender_fitted,
        if unread {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_SUBTEXT0).bg(bg)
        },
    ));
    if !count_str.is_empty() {
        spans.push(Span::styled(
            count_str,
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ));
    }
    spans.push(Span::styled("  ", Style::default().bg(bg)));

    let used_left: usize = spans.iter().map(|s| s.content.width()).sum();
    let middle_w = width.saturating_sub(used_left + right_w);
    let subj = truncate_width(thread.subject(), middle_w);
    let subj_w = subj.width();
    spans.push(Span::styled(
        subj,
        if unread {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
        },
    ));

    let mut content_w = used_left + subj_w;
    let snippet = structured_one_line_preview(thread, now);
    if middle_w > subj_w + 4 && !snippet.is_empty() {
        let snip_w = middle_w - subj_w - 3;
        let snip_short = truncate_width(&snippet, snip_w);
        content_w += 3 + snip_short.width();
        spans.push(Span::styled(
            " — ",
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ));
        spans.push(Span::styled(
            snip_short,
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ));
    }

    let pad = width.saturating_sub(content_w + right_w);
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
    spans.extend(right_spans);
    Line::from(spans)
}

#[allow(clippy::too_many_arguments)]
fn build_thread_two_row_lines(
    out: &mut Vec<Line<'static>>,
    width: usize,
    thread: &Thread,
    labels: &[Label],
    focused: bool,
    selected: bool,
    show_select_col: bool,
    cursor_visible: bool,
    now: DateTime<Local>,
) {
    let unread = thread.is_unread();
    let starred = thread.is_starred();
    let has_draft = thread.has_draft();
    let bg = if selected {
        theme::TINT_SELECTION_BG
    } else {
        Color::Reset
    };

    // Row 1: ▶ [sel]  <Sender> · <Subject>  [Draft] [★] [Labels] <ts>
    let mut right_spans: Vec<Span<'static>> = vec![Span::styled(" ", Style::default().bg(bg))];
    if has_draft {
        right_spans.extend(powerline_pill(
            "Draft",
            theme::MOCHA_CRUST,
            theme::MOCHA_YELLOW,
        ));
        right_spans.push(Span::styled(" ", Style::default().bg(bg)));
    }
    if starred {
        right_spans.push(Span::styled(
            " ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    for lbl in user_label_names(thread, labels, 2) {
        right_spans.extend(powerline_pill(
            truncate_width(&lbl, 12),
            theme::MOCHA_TEXT,
            theme::MOCHA_SURFACE1,
        ));
        right_spans.push(Span::styled(" ", Style::default().bg(bg)));
    }
    let ts = format_smart_timestamp(thread.latest_internal_date_ms(), now);
    right_spans.push(Span::styled(
        format!("{ts} "),
        Style::default()
            .fg(if unread {
                theme::MOCHA_BLUE
            } else {
                theme::MOCHA_OVERLAY0
            })
            .bg(bg),
    ));
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();

    let marker = if focused && cursor_visible {
        "▶ "
    } else {
        "  "
    };
    let mut row1: Vec<Span<'static>> = vec![Span::styled(
        marker,
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )];
    if show_select_col {
        row1.push(Span::styled(
            if selected { "● " } else { "○ " },
            Style::default()
                .fg(if selected {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_OVERLAY0
                })
                .bg(bg),
        ));
    }
    if unread {
        row1.push(Span::styled(
            " ",
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let prefix_w: usize = row1.iter().map(|s| s.content.width()).sum();
    let avail = width.saturating_sub(prefix_w + right_w);
    let count_str = if thread.messages.len() > 1 {
        format!(" ({})", thread.messages.len())
    } else {
        String::new()
    };
    let sender_short = truncate_width(&format_participants(thread), (avail / 3).max(14));
    let sender_style = if unread {
        Style::default()
            .fg(theme::MOCHA_SKY)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_SAPPHIRE).bg(bg)
    };
    row1.push(Span::styled(sender_short.clone(), sender_style));
    if !count_str.is_empty() {
        row1.push(Span::styled(
            count_str.clone(),
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ));
    }
    row1.push(Span::styled(
        " · ",
        Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
    ));

    let subj_max = avail.saturating_sub(sender_short.width() + count_str.width() + 3);
    let subj_short = truncate_width(thread.subject(), subj_max);
    row1.push(Span::styled(
        subj_short,
        if unread {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
        },
    ));

    let used1: usize = row1.iter().map(|s| s.content.width()).sum();
    let pad1 = width.saturating_sub(used1 + right_w);
    if pad1 > 0 {
        row1.push(Span::styled(" ".repeat(pad1), Style::default().bg(bg)));
    }
    row1.extend(right_spans);
    out.push(Line::from(row1));

    // Row 2: indented ╰─ + smart 1-line preview + compact attachment chip
    let branch_color = if focused {
        theme::MOCHA_BLUE
    } else {
        theme::MOCHA_SURFACE2
    };
    let preview = structured_one_line_preview(thread, now);
    let att_hint = {
        let atts = collect_thread_attachments(thread);
        if atts.is_empty() {
            String::new()
        } else {
            format!("  󰁦 {}", atts.len())
        }
    };
    let p_max = width.saturating_sub(6 + att_hint.width());
    let mut row2 = vec![
        Span::styled("  ╰─ ", Style::default().fg(branch_color).bg(bg)),
        Span::styled(
            truncate_width(&preview, p_max),
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ),
    ];
    if !att_hint.is_empty() {
        row2.push(Span::styled(
            att_hint,
            Style::default().fg(theme::MOCHA_SAPPHIRE).bg(bg),
        ));
    }
    let used2: usize = row2.iter().map(|s| s.content.width()).sum();
    let pad2 = width.saturating_sub(used2);
    if pad2 > 0 {
        row2.push(Span::styled(" ".repeat(pad2), Style::default().bg(bg)));
    }
    out.push(Line::from(row2));
}

fn structured_one_line_preview(thread: &Thread, now: DateTime<Local>) -> String {
    if let Some(msg) = thread.latest_message() {
        let bodies = msg.extract_bodies();
        if let Some(ev) = parse_calendar_notification(
            msg.subject(),
            bodies.html.as_deref(),
            bodies.plain.as_deref(),
            bodies.calendar_ics.as_deref(),
        ) {
            let when = ev
                .start
                .map(|s| s.format("%a %b %-d %-I:%M %p").to_string())
                .unwrap_or_default();
            let ended = if is_calendar_event_ended(&ev, now) {
                " [Ended]"
            } else {
                ""
            };
            return format!(" {} {}{}", ev.summary, when, ended);
        }
        if let Some(card) = parse_docs_card(
            msg.from(),
            msg.subject(),
            bodies.html.as_deref(),
            bodies.plain.as_deref(),
        ) {
            let detail = card
                .comments
                .first()
                .map(|c| format!("{}: {}", c.author, c.body))
                .unwrap_or_else(|| card.doc_title.clone());
            return format!("󰈙 [{}] {}", card.doc_type.label(), detail);
        }
    }
    thread.snippet().to_string()
}

fn wrap_preview_lines(text: &str, max_width: usize, max_lines: usize) -> Vec<String> {
    let max_width = max_width.max(8);
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;

    for word in text.split_whitespace() {
        let ww = word.width();
        let needed = if cur.is_empty() { ww } else { 1 + ww };
        if !cur.is_empty() && cur_w + needed > max_width {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0;
            if lines.len() >= max_lines {
                // Append ellipsis to last line
                if let Some(last) = lines.last_mut() {
                    *last = truncate_width(&format!("{last} …"), max_width);
                }
                return lines;
            }
        }
        if !cur.is_empty() {
            cur.push(' ');
            cur_w += 1;
        }
        let clipped = truncate_width(word, max_width.saturating_sub(cur_w));
        cur_w += clipped.width();
        cur.push_str(&clipped);
    }
    if !cur.is_empty() && lines.len() < max_lines {
        lines.push(cur);
    }
    lines
}

fn truncate_spans_to_width(spans: Vec<Span<'static>>, max_width: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for span in spans {
        if used >= max_width {
            break;
        }
        let sw = span.content.width();
        if used + sw <= max_width {
            used += sw;
            out.push(span);
        } else {
            let clipped = truncate_width(span.content.as_ref(), max_width - used);
            out.push(Span::styled(clipped, span.style));
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gmail::{Header, Message, MessagePart};

    fn row_text(buf: &Buffer, y: u16) -> String {
        let mut s = String::new();
        for x in buf.area.x..buf.area.x + buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s
    }

    #[test]
    fn teaser_card_renders_transparent_border_and_three_emails() {
        let now = Local::now();
        let ms = now.timestamp_millis();
        let previews = vec![
            TeaserPreview {
                sender: "GitHub".to_string(),
                subject: "PR #42 merged".to_string(),
                snippet: "All checks passed".to_string(),
                internal_date_ms: ms,
                msg_count: 2,
                has_draft: false,
                is_starred: false,
                user_labels: Vec::new(),
            },
            TeaserPreview {
                sender: "Stripe".to_string(),
                subject: "Monthly invoice ready".to_string(),
                snippet: "Invoice #1234".to_string(),
                internal_date_ms: ms,
                msg_count: 1,
                has_draft: false,
                is_starred: false,
                user_labels: Vec::new(),
            },
            TeaserPreview {
                sender: "Cloudflare".to_string(),
                subject: "Build succeeded".to_string(),
                snippet: "Deployed to edge".to_string(),
                internal_date_ms: ms,
                msg_count: 1,
                has_draft: false,
                is_starred: false,
                user_labels: Vec::new(),
            },
        ];

        let mut lines = Vec::new();
        build_teaser_card_lines(&mut lines, 96, "Updates", 7, &previews, true, true, now);
        assert_eq!(lines.len(), 5);

        let mut buf = Buffer::empty(Rect::new(0, 0, 96, 5));
        for (y, line) in lines.iter().enumerate() {
            buf.set_line(0, y as u16, line, 96);
        }

        // Focused teaser card uses MOCHA_BLUE border and transparent Color::Reset interior
        assert_eq!(buf[(0, 0)].symbol(), "╭");
        assert_eq!(buf[(0, 0)].fg, theme::MOCHA_BLUE);
        assert_eq!(buf[(0, 0)].bg, Color::Reset);
        assert_eq!(buf[(0, 4)].symbol(), "╰");

        let top = row_text(&buf, 0);
        assert!(top.contains("▶"));
        assert!(top.contains("Updates"));
        assert!(top.contains("7 new"));
        assert!(top.contains("+4 more"));
        assert!(!top.contains("Enter open"));
        assert!(row_text(&buf, 1).contains("GitHub"));
        assert!(row_text(&buf, 1).contains("PR #42 merged"));
        assert!(row_text(&buf, 2).contains("Stripe"));
        assert!(row_text(&buf, 3).contains("Cloudflare"));
    }

    #[test]
    fn focused_card_has_transparent_background_blue_border_and_embedded_header() {
        let now = Local::now();
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![Message {
                id: "m1".to_string(),
                thread_id: "t1".to_string(),
                label_ids: vec!["INBOX".to_string(), "UNREAD".to_string()],
                snippet: "Hello world preview text".to_string(),
                history_id: None,
                internal_date: Some(now.timestamp_millis().to_string()),
                payload: Some(MessagePart {
                    part_id: None,
                    mime_type: Some("text/plain".to_string()),
                    filename: None,
                    headers: vec![
                        Header {
                            name: "From".to_string(),
                            value: "Alice <alice@example.com>".to_string(),
                        },
                        Header {
                            name: "Subject".to_string(),
                            value: "Release Ready".to_string(),
                        },
                    ],
                    body: None,
                    parts: Vec::new(),
                }),
                size_estimate: None,
            }],
        };

        let mut lines = Vec::new();
        build_thread_card_lines(&mut lines, 90, &thread, &[], true, false, false, true, now);
        let mut buf = Buffer::empty(Rect::new(0, 0, 90, lines.len() as u16));
        for (y, l) in lines.iter().enumerate() {
            buf.set_line(0, y as u16, l, 90);
        }

        // Focused card border is MOCHA_BLUE, interior background is strictly Color::Reset (transparent)
        assert_eq!(buf[(0, 0)].fg, theme::MOCHA_BLUE);
        assert_eq!(buf[(4, 1)].bg, Color::Reset);
        assert!(row_text(&buf, 0).contains("▶"));
        assert!(row_text(&buf, 0).contains("Alice"));
        assert!(row_text(&buf, 1).contains("Release Ready"));
        assert!(row_text(&buf, 2).contains("Hello world preview text"));
    }
}
