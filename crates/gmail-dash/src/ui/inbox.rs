//! Screen 1 — Full-Width Inbox List (top tab bar, teaser cards, date dividers, 3 layouts).

use std::collections::HashSet;

use chrono::Local;
use dash_ui::footer::KeyHint;
use dash_ui::theme;
use dash_ui::vi_input::ViInput;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Widget};
use unicode_width::UnicodeWidthStr;

use crate::config::TabConfig;
use crate::docs_card::parse_docs_card;
use crate::gmail::Thread;
use crate::ics::parse_calendar_notification;
use crate::state::LayoutMode;
use crate::ui::{
    date_group_for_ms, fit_width, format_participants, format_smart_timestamp, truncate_width,
    DateGroup,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeaserPreview {
    pub sender: String,
    pub subject: String,
    pub internal_date_ms: i64,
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
                .with_placeholder("Filter sender, subject, body... (Alt-q toggle quotes)"),
            local_filter_query: String::new(),
            local_filter_include_quotes: false,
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
    pub threads: &'a std::collections::HashMap<String, Thread>,
    pub layout: LayoutMode,
    pub unread_only: bool,
    pub syncing: bool,
    pub loading_more: bool,
    pub state: &'a mut InboxViewState,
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
            "Enter",
            if is_teaser { "Switch Tab" } else { "Open" },
            is_teaser || is_thread,
        ),
        KeyHint::new("D", "Dismiss", is_teaser),
        KeyHint::enabled("n", "Compose"),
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
        let prompt = " / ";
        buf.set_line(
            bar.x,
            bar.y,
            &Line::from(Span::styled(prompt, theme::key_hint_style())),
            prompt.len() as u16,
        );
        let qbadge = if ctx.state.local_filter_include_quotes {
            " [+quotes] "
        } else {
            " [no-quotes] "
        };
        let qb_w = qbadge.len() as u16;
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

    render_list(chunks[2], buf, ctx);
    cursor_pos
}

fn render_tab_bar(area: Rect, buf: &mut Buffer, ctx: &InboxRenderContext<'_>) {
    // Clear top bar
    for x in area.x..area.x + area.width {
        buf[(x, area.y)]
            .set_symbol(" ")
            .set_style(theme::base_style());
    }

    let mut right_parts: Vec<Span<'static>> = Vec::new();
    if let Some(ref sq) = ctx.state.server_search_query {
        right_parts.push(Span::styled(
            format!(" Search: {} ", truncate_width(sq, 24)),
            Style::default()
                .bg(theme::TINT_HIGHLIGHT_BG)
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
        right_parts.push(Span::raw(" "));
    }
    if !ctx.state.local_filter_query.is_empty() {
        right_parts.push(Span::styled(
            format!(" /{} ", truncate_width(&ctx.state.local_filter_query, 18)),
            Style::default()
                .bg(theme::TINT_ACTIVE_TAB_BG)
                .fg(theme::MOCHA_SKY),
        ));
        right_parts.push(Span::raw(" "));
    }
    if ctx.unread_only {
        right_parts.push(Span::styled(
            " Unread ",
            Style::default()
                .bg(theme::TINT_UNREAD_BG)
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        ));
        right_parts.push(Span::raw(" "));
    }
    if ctx.syncing {
        right_parts.push(Span::styled("Syncing", theme::info_style()));
    }

    let right_line = Line::from(right_parts);
    let right_w = right_line.width() as u16;
    let max_tabs_w = area.width.saturating_sub(right_w + 1);

    let mut tab_spans: Vec<Span<'static>> = Vec::new();
    for (idx, tab) in ctx.tabs.iter().enumerate() {
        let unread = ctx.tab_unread_counts.get(idx).copied().unwrap_or(0);
        let label = if unread > 0 {
            format!(" {} {} ({}) ", idx + 1, tab.name, unread)
        } else {
            format!(" {} {} ", idx + 1, tab.name)
        };
        let is_active = idx == ctx.active_tab && ctx.state.server_search_query.is_none();
        // Highlight active tab via TINT_ACTIVE_TAB_BG (NOT underline)
        let style = if is_active {
            theme::active_tab_style()
        } else if unread > 0 {
            Style::default().fg(theme::MOCHA_TEXT).bg(Color::Reset)
        } else {
            theme::inactive_tab_style()
        };
        tab_spans.push(Span::styled(label, style));
        tab_spans.push(Span::raw(" "));
    }

    let tabs_line = Line::from(tab_spans);
    buf.set_line(area.x, area.y, &tabs_line, max_tabs_w);

    if right_w > 0 && right_w <= area.width {
        let rx = area.x + area.width - right_w;
        buf.set_line(rx, area.y, &right_line, right_w);
    }
}

enum RenderRow<'a> {
    Divider(DateGroup),
    Teaser {
        item_idx: usize,
        target_tab: &'a str,
        unread_count: usize,
        previews: &'a [TeaserPreview],
    },
    Thread {
        item_idx: usize,
        thread: &'a Thread,
    },
}

fn render_list(area: Rect, buf: &mut Buffer, ctx: &mut InboxRenderContext<'_>) {
    // Clear list area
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
    let mut rows: Vec<RenderRow<'_>> = Vec::new();
    let mut last_group: Option<DateGroup> = None;
    let mut cursor_row_idx = 0usize;

    for (idx, item) in ctx.items.iter().enumerate() {
        match item {
            InboxItem::Teaser {
                target_tab,
                unread_count,
                previews,
                ..
            } => {
                if idx == ctx.state.cursor {
                    cursor_row_idx = rows.len();
                }
                rows.push(RenderRow::Teaser {
                    item_idx: idx,
                    target_tab,
                    unread_count: *unread_count,
                    previews,
                });
            }
            InboxItem::Thread(tid) => {
                if let Some(thread) = ctx.threads.get(tid) {
                    let grp = date_group_for_ms(thread.internal_date_ms(), now);
                    if last_group != Some(grp) {
                        rows.push(RenderRow::Divider(grp));
                        last_group = Some(grp);
                    }
                    if idx == ctx.state.cursor {
                        cursor_row_idx = rows.len();
                    }
                    rows.push(RenderRow::Thread {
                        item_idx: idx,
                        thread,
                    });
                }
            }
        }
    }

    let row_height = |r: &RenderRow<'_>| -> u16 {
        match r {
            RenderRow::Divider(_) => 1,
            RenderRow::Teaser { previews, .. } => (previews.len().clamp(1, 3) as u16) + 2,
            RenderRow::Thread { .. } => match ctx.layout {
                LayoutMode::OneRow => 1,
                LayoutMode::TwoRow => 2,
                LayoutMode::Card => 5,
            },
        }
    };

    // Keep cursor visible by adjusting scroll (in RenderRow indices)
    if cursor_row_idx < ctx.state.scroll {
        ctx.state.scroll = cursor_row_idx;
    } else {
        loop {
            let mut h = 0u16;
            for r in rows
                .iter()
                .skip(ctx.state.scroll)
                .take(cursor_row_idx + 1 - ctx.state.scroll)
            {
                h = h.saturating_add(row_height(r));
            }
            if h <= area.height || ctx.state.scroll >= cursor_row_idx {
                break;
            }
            ctx.state.scroll += 1;
        }
    }

    let mut y = area.y;
    for r in rows.iter().skip(ctx.state.scroll) {
        let rh = row_height(r);
        if y + rh > area.y + area.height {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, rh);
        match r {
            RenderRow::Divider(grp) => render_date_divider(row_rect, buf, *grp),
            RenderRow::Teaser {
                item_idx,
                target_tab,
                unread_count,
                previews,
            } => {
                let focused = *item_idx == ctx.state.cursor;
                render_teaser_card(
                    row_rect,
                    buf,
                    target_tab,
                    *unread_count,
                    previews,
                    focused,
                    now,
                );
            }
            RenderRow::Thread { item_idx, thread } => {
                let focused = *item_idx == ctx.state.cursor;
                let selected = ctx.state.selected_threads.contains(&thread.id);
                match ctx.layout {
                    LayoutMode::OneRow => {
                        render_thread_one_row(row_rect, buf, thread, focused, selected, now);
                    }
                    LayoutMode::TwoRow => {
                        render_thread_two_row(row_rect, buf, thread, focused, selected, now);
                    }
                    LayoutMode::Card => {
                        render_thread_card(row_rect, buf, thread, focused, selected, now);
                    }
                }
                if !ctx.state.local_filter_query.trim().is_empty() {
                    highlight_query_in_rect(buf, row_rect, ctx.state.local_filter_query.trim());
                }
            }
        }
        y = y.saturating_add(rh);
    }

    if ctx.loading_more && y < area.y + area.height {
        buf.set_line(
            area.x + 2,
            y,
            &Line::from(Span::styled(
                "Loading older threads...",
                theme::info_style().add_modifier(Modifier::ITALIC),
            )),
            area.width.saturating_sub(4),
        );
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

fn render_date_divider(area: Rect, buf: &mut Buffer, group: DateGroup) {
    let label = format!(" {} ", group.label());
    let rest_w = usize::from(area.width).saturating_sub(label.width() + 2);
    let line = Line::from(vec![
        Span::styled("──", theme::border_style()),
        Span::styled(label, theme::muted_style().add_modifier(Modifier::BOLD)),
        Span::styled("─".repeat(rest_w), theme::border_style()),
    ]);
    buf.set_line(area.x, area.y, &line, area.width);
}

fn render_teaser_card(
    area: Rect,
    buf: &mut Buffer,
    target_tab: &str,
    unread_count: usize,
    previews: &[TeaserPreview],
    focused: bool,
    now: chrono::DateTime<Local>,
) {
    // Transparent background (Color::Reset) both focused and unfocused
    let accent = if target_tab.eq_ignore_ascii_case("Updates") {
        theme::MOCHA_SAPPHIRE
    } else if target_tab.eq_ignore_ascii_case("Forums") {
        theme::MOCHA_MAUVE
    } else {
        theme::MOCHA_TEAL
    };

    let border_style = if focused {
        Style::default().fg(accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(accent)
    };

    let title_left = Line::from(vec![
        Span::styled(
            if focused { " ▸ " } else { " " },
            Style::default()
                .fg(accent)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{target_tab} · {unread_count} new "),
            Style::default()
                .fg(accent)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ),
    ]);

    let title_right = Line::from(Span::styled(
        " Enter open · D dismiss ",
        if focused {
            theme::key_hint_style().bg(Color::Reset)
        } else {
            theme::muted_style().bg(Color::Reset)
        },
    ))
    .right_aligned();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border_style)
        .title_top(title_left)
        .title_top(title_right)
        .style(Style::default().fg(theme::MOCHA_TEXT).bg(Color::Reset));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width < 12 || inner.height == 0 {
        return;
    }

    for (row_idx, preview) in previews.iter().take(usize::from(inner.height)).enumerate() {
        let y = inner.y + row_idx as u16;
        let ts = format_smart_timestamp(preview.internal_date_ms, now);
        let ts_w = ts.width() as u16;
        let ts_x = inner.x + inner.width.saturating_sub(ts_w + 1);
        let left_limit = ts_x.saturating_sub(inner.x).saturating_sub(1);

        let sender_w = 18usize.min(usize::from(inner.width) / 4);
        let sender_fitted = fit_width(&preview.sender, sender_w);
        // Prefix: " • " (3) + sender_w + "  " (2)
        let subj_max = usize::from(left_limit).saturating_sub(3 + sender_w + 2);
        let subj_short = truncate_width(&preview.subject, subj_max);

        let line = Line::from(vec![
            Span::styled(" • ", Style::default().fg(accent).bg(Color::Reset)),
            Span::styled(
                sender_fitted,
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ", Style::default().bg(Color::Reset)),
            Span::styled(
                subj_short,
                Style::default().fg(theme::MOCHA_SUBTEXT1).bg(Color::Reset),
            ),
        ]);
        buf.set_line(inner.x, y, &line, left_limit);

        // Clear right timestamp gutter with transparent bg so wide emoji never shift timestamp
        for x in ts_x.saturating_sub(1)..inner.x + inner.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().fg(theme::MOCHA_TEXT).bg(Color::Reset));
        }
        buf.set_line(
            ts_x,
            y,
            &Line::from(Span::styled(
                ts,
                Style::default().fg(theme::MOCHA_OVERLAY1).bg(Color::Reset),
            )),
            ts_w,
        );
    }
}

fn structured_preview(thread: &Thread) -> Option<String> {
    let msg = thread.latest_message()?;
    let bodies = msg.extract_bodies();
    if let Some(ev) = parse_calendar_notification(
        msg.subject(),
        bodies.html.as_deref(),
        bodies.plain.as_deref(),
        bodies.calendar_ics.as_deref(),
    ) {
        let when = ev
            .start
            .map(|s| s.format("%a %b %e %H:%M").to_string())
            .unwrap_or_default();
        return Some(format!("📅 {} {}", ev.summary, when));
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
        return Some(format!("📝 [{}] {}", card.doc_type.label(), detail));
    }
    None
}

fn render_thread_one_row(
    area: Rect,
    buf: &mut Buffer,
    thread: &Thread,
    focused: bool,
    selected: bool,
    now: chrono::DateTime<Local>,
) {
    let unread = thread.is_unread();
    let starred = thread.is_starred();
    let has_draft = thread.has_draft();
    let bg = if selected {
        theme::TINT_SELECTION_BG
    } else if focused {
        theme::MOCHA_SURFACE0
    } else {
        Color::Reset
    };

    for x in area.x..area.x + area.width {
        buf[(x, area.y)]
            .set_symbol(" ")
            .set_style(Style::default().bg(bg).fg(theme::MOCHA_TEXT));
    }

    let width = usize::from(area.width);
    let ts = format_smart_timestamp(thread.internal_date_ms(), now);
    let ts_w = ts.width().max(8);

    let cursor_ch = if focused { "▸" } else { " " };
    let sel_ch = if selected { "●" } else { "○" };
    let unread_ch = if unread { "•" } else { " " };
    let star_ch = if starred { "★" } else { " " };

    let count_str = if thread.messages.len() > 1 {
        format!(" ({})", thread.messages.len())
    } else {
        String::new()
    };
    let sender_col_w = 22usize.min(width / 4);
    let sender_text = format_participants(thread);
    let sender_fitted = fit_width(&sender_text, sender_col_w.saturating_sub(count_str.len()));

    // Prefix width: cursor(1) + sp + sel(1) + sp + unread(1) + star(1) + sp + sender + count + sp(2)
    let prefix_w = 1 + 1 + 1 + 1 + 1 + 1 + 1 + sender_col_w + 2;
    let middle_w = width.saturating_sub(prefix_w + ts_w + 2);

    let subj = thread.subject();
    let snippet = structured_preview(thread).unwrap_or_else(|| thread.snippet().to_string());
    let draft_tag = if has_draft { "[Draft] " } else { "" };

    let subj_style = if unread {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
    };

    let sender_style = if unread {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT0).bg(bg)
    };

    let mut spans = vec![
        Span::styled(cursor_ch, Style::default().fg(theme::MOCHA_MAUVE).bg(bg)),
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(
            sel_ch,
            Style::default()
                .fg(if selected {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_SURFACE2
                })
                .bg(bg),
        ),
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(
            unread_ch,
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(star_ch, Style::default().fg(theme::MOCHA_YELLOW).bg(bg)),
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(sender_fitted, sender_style),
        Span::styled(count_str, Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg)),
        Span::styled("  ", Style::default().bg(bg)),
    ];

    if !draft_tag.is_empty() {
        spans.push(Span::styled(
            draft_tag,
            Style::default()
                .fg(theme::MOCHA_RED)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let subj_max = middle_w.saturating_sub(draft_tag.len());
    let subj_display = truncate_width(subj, subj_max);
    let subj_used = draft_tag.len() + subj_display.width();
    spans.push(Span::styled(subj_display, subj_style));

    if middle_w > subj_used + 4 && !snippet.is_empty() {
        let snip_w = middle_w - subj_used - 3;
        spans.push(Span::styled(
            " — ",
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(bg),
        ));
        spans.push(Span::styled(
            truncate_width(&snippet, snip_w),
            Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg),
        ));
    }

    let left_line = Line::from(spans);
    let ts_w = ts.width() as u16;
    let ts_x = area.x + area.width.saturating_sub(ts_w + 1);
    let left_limit = ts_x.saturating_sub(area.x).saturating_sub(1);
    buf.set_line(area.x, area.y, &left_line, left_limit);

    // Clear right timestamp gutter so wide emoji never bleed into or shift the timestamp
    for x in ts_x.saturating_sub(1)..area.x + area.width {
        buf[(x, area.y)]
            .set_symbol(" ")
            .set_style(Style::default().bg(bg).fg(theme::MOCHA_TEXT));
    }
    let ts_style = if unread {
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg)
    };
    buf.set_line(ts_x, area.y, &Line::from(Span::styled(ts, ts_style)), ts_w);
}

fn render_thread_two_row(
    area: Rect,
    buf: &mut Buffer,
    thread: &Thread,
    focused: bool,
    selected: bool,
    now: chrono::DateTime<Local>,
) {
    let unread = thread.is_unread();
    let starred = thread.is_starred();
    let bg = if selected {
        theme::TINT_SELECTION_BG
    } else if focused {
        theme::MOCHA_SURFACE0
    } else {
        Color::Reset
    };

    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(bg).fg(theme::MOCHA_TEXT));
        }
    }

    let ts = format_smart_timestamp(thread.internal_date_ms(), now);
    let ts_w = ts.width() as u16;
    let ts_col_w = ts.width().max(10);
    let cursor_ch = if focused { "▸" } else { " " };
    let sel_ch = if selected { "●" } else { "○" };
    let unread_ch = if unread { "•" } else { " " };
    let star_ch = if starred { "★" } else { " " };

    let sender = format_participants(thread);
    let count_str = if thread.messages.len() > 1 {
        format!(" ({})", thread.messages.len())
    } else {
        String::new()
    };

    let subj_style = if unread {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
    };

    // Prefix columns: cursor(1) + sp(1) + sel(1) + sp(1) + unread(1) + star(1) + sp(1) = 7
    let avail1 = usize::from(area.width).saturating_sub(7 + ts_col_w + 2);
    let sender_short = truncate_width(&sender, (avail1 / 3).max(14));
    let subj_short = truncate_width(
        thread.subject(),
        avail1.saturating_sub(sender_short.width() + count_str.width() + 2),
    );

    let line1 = Line::from(vec![
        Span::styled(cursor_ch, Style::default().fg(theme::MOCHA_MAUVE).bg(bg)),
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(
            sel_ch,
            Style::default()
                .fg(if selected {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_SURFACE2
                })
                .bg(bg),
        ),
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(unread_ch, Style::default().fg(theme::MOCHA_BLUE).bg(bg)),
        Span::styled(star_ch, Style::default().fg(theme::MOCHA_YELLOW).bg(bg)),
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(
            sender_short,
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(bg)
                .add_modifier(if unread {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::styled(count_str, Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg)),
        Span::styled("  ", Style::default().bg(bg)),
        Span::styled(subj_short, subj_style),
    ]);
    let ts_x = area.x + area.width.saturating_sub(ts_w + 1);
    let left_limit = ts_x.saturating_sub(area.x).saturating_sub(1);
    buf.set_line(area.x, area.y, &line1, left_limit);

    // Clear right timestamp gutter so wide emoji subjects never shift/overlap timestamp
    for x in ts_x.saturating_sub(1)..area.x + area.width {
        buf[(x, area.y)]
            .set_symbol(" ")
            .set_style(Style::default().bg(bg).fg(theme::MOCHA_TEXT));
    }
    let ts_style = if unread {
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg)
    };
    buf.set_line(ts_x, area.y, &Line::from(Span::styled(ts, ts_style)), ts_w);

    if area.height >= 2 {
        let preview = structured_preview(thread).unwrap_or_else(|| thread.snippet().to_string());
        let line2 = Line::from(vec![
            Span::styled("       ", Style::default().bg(bg)),
            Span::styled(
                truncate_width(&preview, usize::from(area.width).saturating_sub(8)),
                Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg),
            ),
        ]);
        buf.set_line(area.x, area.y + 1, &line2, area.width);
    }
}

fn render_thread_card(
    area: Rect,
    buf: &mut Buffer,
    thread: &Thread,
    focused: bool,
    selected: bool,
    now: chrono::DateTime<Local>,
) {
    let unread = thread.is_unread();
    let starred = thread.is_starred();
    let bg = if selected {
        theme::TINT_SELECTION_BG
    } else if focused {
        theme::MOCHA_SURFACE0
    } else {
        Color::Reset
    };

    let border_style = if focused {
        theme::focused_border_style()
    } else if selected {
        theme::success_style()
    } else {
        theme::border_style()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(bg).fg(theme::MOCHA_TEXT));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let ts = format_smart_timestamp(thread.internal_date_ms(), now);
    let sender = format_participants(thread);
    let count_str = if thread.messages.len() > 1 {
        format!(" ({})", thread.messages.len())
    } else {
        String::new()
    };

    let line1 = Line::from(vec![
        Span::styled(
            if focused { "▸ " } else { "  " },
            Style::default().fg(theme::MOCHA_MAUVE).bg(bg),
        ),
        Span::styled(
            if selected { "● " } else { "○ " },
            Style::default()
                .fg(if selected {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_SURFACE2
                })
                .bg(bg),
        ),
        Span::styled(
            if unread { "• " } else { "" },
            Style::default().fg(theme::MOCHA_BLUE).bg(bg),
        ),
        Span::styled(
            if starred { "★ " } else { "" },
            Style::default().fg(theme::MOCHA_YELLOW).bg(bg),
        ),
        Span::styled(
            truncate_width(
                &sender,
                usize::from(inner.width).saturating_sub(ts.len() + 14),
            ),
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .bg(bg)
                .add_modifier(if unread {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::styled(count_str, Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg)),
    ]);
    buf.set_line(
        inner.x,
        inner.y,
        &line1,
        inner.width.saturating_sub(ts.len() as u16 + 1),
    );

    let ts_w = ts.width() as u16;
    let ts_x = inner.x + inner.width.saturating_sub(ts_w);
    buf.set_line(
        ts_x,
        inner.y,
        &Line::from(Span::styled(
            ts,
            Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg),
        )),
        ts_w,
    );

    if inner.height >= 2 {
        let subj_style = if unread {
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_SUBTEXT1).bg(bg)
        };
        let line2 = Line::from(Span::styled(
            format!(
                "  {}",
                truncate_width(thread.subject(), usize::from(inner.width).saturating_sub(2))
            ),
            subj_style,
        ));
        buf.set_line(inner.x, inner.y + 1, &line2, inner.width);
    }

    if inner.height >= 3 {
        let preview = structured_preview(thread).unwrap_or_else(|| thread.snippet().to_string());
        let line3 = Line::from(Span::styled(
            format!(
                "  {}",
                truncate_width(&preview, usize::from(inner.width).saturating_sub(2))
            ),
            Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg),
        ));
        buf.set_line(inner.x, inner.y + 2, &line3, inner.width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                internal_date_ms: ms,
            },
            TeaserPreview {
                sender: "Stripe".to_string(),
                subject: "Monthly invoice ready".to_string(),
                internal_date_ms: ms,
            },
            TeaserPreview {
                sender: "Cloudflare".to_string(),
                subject: "Build succeeded".to_string(),
                internal_date_ms: ms,
            },
        ];

        let mut buf = Buffer::empty(Rect::new(0, 0, 90, 5));
        render_teaser_card(buf.area, &mut buf, "Updates", 7, &previews, true, now);

        // Verify rounded border with distinct Sapphire color and transparent background
        assert_eq!(buf[(0, 0)].symbol(), "╭");
        assert_eq!(buf[(0, 0)].fg, theme::MOCHA_SAPPHIRE);
        assert_eq!(buf[(0, 0)].bg, Color::Reset);
        assert_eq!(buf[(0, 4)].symbol(), "╰");

        // Every cell inside the teaser card must use transparent Color::Reset background
        for y in 0..5 {
            for x in 0..90 {
                assert_eq!(buf[(x, y)].bg, Color::Reset);
            }
        }

        let top = row_text(&buf, 0);
        assert!(top.contains("▸ Updates · 7 new"));
        assert!(top.contains("Enter open · D dismiss"));
        assert!(row_text(&buf, 1).contains("GitHub"));
        assert!(row_text(&buf, 1).contains("PR #42 merged"));
        assert!(row_text(&buf, 2).contains("Stripe"));
        assert!(row_text(&buf, 2).contains("Monthly invoice ready"));
        assert!(row_text(&buf, 3).contains("Cloudflare"));
        assert!(row_text(&buf, 3).contains("Build succeeded"));
    }
}
