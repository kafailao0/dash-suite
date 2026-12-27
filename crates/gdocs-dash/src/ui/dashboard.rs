//! Unified Google Docs & Sheets Dashboard (`DocList`) view with action-first triage grouping,
//! Nerd Font icons, powerline rounded pills, inline badges, and narrow-terminal fallback.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use dash_ui::footer::SPINNER_FRAMES;
use dash_ui::modals::highlight_search_spans;
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use dash_ui::vi_input::ViInput;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::model::{
    format_relative_time, CommentSummary, DashboardTab, DriveComment, DriveFile, DriveUser,
    FileKind, TriageGroup, TypeFilter,
};
use crate::state::{AppState, SnoozeEntry, MAX_ATTENTION_AGE_SECS};

/// Powerline rounded pill caps (matching `gmail-dash` / `keep-dash`).
pub const PILL_LEFT: &str = "\u{e0b6}";
pub const PILL_RIGHT: &str = "\u{e0b4}";

/// Per-tab live triage counts rendered in the top tab bar (`!attn · open · snoozed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TabCounts {
    pub attention: usize,
    pub open: usize,
    pub snoozed: usize,
}

/// Inline update reasons computed for a dashboard file row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileAttentionInfo {
    pub unseen_for_you: usize,
    pub unseen_modified: bool,
    pub forced_unread: bool,
    pub is_stale_30d: bool,
}

impl FileAttentionInfo {
    pub fn needs_attention(self) -> bool {
        self.forced_unread
            || (!self.is_stale_30d && (self.unseen_for_you > 0 || self.unseen_modified))
    }

    pub fn is_unread(self) -> bool {
        self.needs_attention()
    }
}

/// A flattened visual row in the grouped dashboard list.
#[derive(Debug, Clone)]
pub enum DashboardRow {
    GroupHeader {
        group: TriageGroup,
        count: usize,
        collapsible: bool,
        collapsed: bool,
    },
    ZeroAttention,
    File {
        file: Box<DriveFile>,
        group: TriageGroup,
        comments: CommentSummary,
        attention: FileAttentionInfo,
        snooze: Option<SnoozeEntry>,
    },
}

impl DashboardRow {
    pub fn file(&self) -> Option<&DriveFile> {
        match self {
            Self::File { file, .. } => Some(file.as_ref()),
            Self::GroupHeader { .. } | Self::ZeroAttention => None,
        }
    }

    pub fn is_selectable(&self) -> bool {
        match self {
            Self::File { .. } => true,
            Self::GroupHeader { collapsible, .. } => *collapsible,
            Self::ZeroAttention => false,
        }
    }

    pub fn collapsible_group(&self) -> Option<TriageGroup> {
        match self {
            Self::GroupHeader {
                group,
                collapsible: true,
                ..
            } => Some(*group),
            _ => None,
        }
    }
}

/// Compute attention metadata for a file under the 30-day staleness cutoff.
pub fn compute_file_attention(
    file: &DriveFile,
    comments: Option<&[DriveComment]>,
    state: &AppState,
    me: Option<&DriveUser>,
    now: DateTime<Utc>,
) -> FileAttentionInfo {
    let is_stale_30d = file
        .modified_time
        .map(|m| now.signed_duration_since(m).num_seconds() > MAX_ATTENTION_AGE_SECS)
        .unwrap_or(true);
    let forced_unread = state.forced_unread.contains(&file.id);
    let unseen_for_you = state.unseen_for_you_count(&file.id, comments, me);
    let unseen_modified = state.has_unseen_recent_activity(file, now);
    FileAttentionInfo {
        unseen_for_you,
        unseen_modified,
        forced_unread,
        is_stale_30d,
    }
}

/// Compute `(attention, open, snoozed)` counts for a file list under the active type filter.
pub fn compute_tab_counts<'a>(
    files: &[DriveFile],
    type_filter: TypeFilter,
    comments_lookup: &impl Fn(&str) -> Option<&'a [DriveComment]>,
    state: &AppState,
    me: Option<&DriveUser>,
    now: DateTime<Utc>,
) -> TabCounts {
    let mut counts = TabCounts::default();
    for file in files {
        if !type_filter.matches(file.kind) {
            continue;
        }
        if state.is_snoozed(&file.id, now) {
            counts.snoozed += 1;
        } else {
            counts.open += 1;
            let attn = compute_file_attention(file, comments_lookup(&file.id), state, me, now);
            if attn.needs_attention() {
                counts.attention += 1;
            }
        }
    }
    counts
}

/// Group & sort dashboard files into `Needs My Attention`, `Recently Viewed & Active`,
/// and `Other / Snoozed` across ALL 4 tabs, honoring collapse flags and live search filtering.
#[allow(clippy::too_many_arguments)]
pub fn build_triage_rows<'a>(
    files: &[DriveFile],
    type_filter: TypeFilter,
    local_filter: Option<&str>,
    remote_match_ids: &HashSet<String>,
    comment_summaries: &impl Fn(&str) -> CommentSummary,
    comments_lookup: &impl Fn(&str) -> Option<&'a [DriveComment]>,
    state: &AppState,
    me: Option<&DriveUser>,
    now: DateTime<Utc>,
) -> Vec<DashboardRow> {
    let filter_lower = local_filter
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());
    let searching = filter_lower.is_some();

    let mut needs_attention = Vec::new();
    let mut recent = Vec::new();
    let mut snoozed = Vec::new();

    for file in files {
        if !type_filter.matches(file.kind) {
            continue;
        }
        if let Some(ref needle) = filter_lower {
            // Preserve Drive API `fullText` remote search matches untouched; filter local items by substring.
            if !remote_match_ids.contains(&file.id) {
                let name_match = file.name.to_ascii_lowercase().contains(needle);
                let owner_match = file.owner_label().to_ascii_lowercase().contains(needle);
                let editor_match = file
                    .last_editor_label()
                    .to_ascii_lowercase()
                    .contains(needle);
                if !name_match && !owner_match && !editor_match {
                    continue;
                }
            }
        }

        let summary = comment_summaries(&file.id);
        let raw_comments = comments_lookup(&file.id);
        let attention = compute_file_attention(file, raw_comments, state, me, now);
        let snooze = state.snooze_entry(&file.id, now).cloned();

        if snooze.is_some() {
            snoozed.push((file.clone(), summary, attention, snooze));
        } else if attention.needs_attention() {
            needs_attention.push((file.clone(), summary, attention, None));
        } else {
            recent.push((file.clone(), summary, attention, None));
        }
    }

    // Prioritize items with unseen @-mentions / forced unread, then recency.
    needs_attention.sort_by(|a, b| {
        b.2.unseen_for_you
            .cmp(&a.2.unseen_for_you)
            .then_with(|| b.2.forced_unread.cmp(&a.2.forced_unread))
            .then_with(|| b.0.modified_time.cmp(&a.0.modified_time))
    });
    recent.sort_by_key(|a| std::cmp::Reverse(a.0.modified_time));
    snoozed.sort_by_key(|a| a.3.as_ref().and_then(|s| s.wake_at));

    let total_files = needs_attention.len() + recent.len() + snoozed.len();
    if total_files == 0 && searching {
        return Vec::new();
    }

    let recent_collapsed = !searching && state.collapsed_recent;
    let snoozed_collapsed = !searching && state.collapsed_snoozed;

    let mut rows = Vec::new();

    // 1. Needs My Attention (always shown with zero-state when not empty-cold-start)
    if total_files > 0 {
        rows.push(DashboardRow::GroupHeader {
            group: TriageGroup::NeedsAttention,
            count: needs_attention.len(),
            collapsible: false,
            collapsed: false,
        });
        if needs_attention.is_empty() {
            rows.push(DashboardRow::ZeroAttention);
        } else {
            for (file, comments, attention, snooze) in needs_attention {
                rows.push(DashboardRow::File {
                    file: Box::new(file),
                    group: TriageGroup::NeedsAttention,
                    comments,
                    attention,
                    snooze,
                });
            }
        }
    }

    // 2. Recently Viewed & Active (selectable & collapsible)
    if !recent.is_empty() {
        rows.push(DashboardRow::GroupHeader {
            group: TriageGroup::Recent,
            count: recent.len(),
            collapsible: true,
            collapsed: recent_collapsed,
        });
        if !recent_collapsed {
            for (file, comments, attention, snooze) in recent {
                rows.push(DashboardRow::File {
                    file: Box::new(file),
                    group: TriageGroup::Recent,
                    comments,
                    attention,
                    snooze,
                });
            }
        }
    }

    // 3. Other / Snoozed (collapsed by default, auto-expanded during search)
    if !snoozed.is_empty() {
        rows.push(DashboardRow::GroupHeader {
            group: TriageGroup::Snoozed,
            count: snoozed.len(),
            collapsible: true,
            collapsed: snoozed_collapsed,
        });
        if !snoozed_collapsed {
            for (file, comments, attention, snooze) in snoozed {
                rows.push(DashboardRow::File {
                    file: Box::new(file),
                    group: TriageGroup::Snoozed,
                    comments,
                    attention,
                    snooze,
                });
            }
        }
    }

    rows
}

/// View inputs passed to [`render_dashboard`].
pub struct DashboardView<'a> {
    pub active_tab: DashboardTab,
    pub tab_counts: [TabCounts; 4],
    pub type_filter: TypeFilter,
    pub search_active: bool,
    pub active_search_query: Option<&'a str>,
    pub highlight_query: Option<&'a str>,
    pub rows: &'a [DashboardRow],
    pub cursor: usize,
    pub scroll: usize,
    pub marked_ids: &'a HashSet<String>,
    pub selected_comments: &'a [DriveComment],
    pub user_email: Option<&'a str>,
    pub offline: bool,
    pub syncing: bool,
    pub spinner_tick: usize,
    pub now: DateTime<Utc>,
}

/// Render the unified Dashboard header, optional search bar, triage list, and right detail pane.
pub fn render_dashboard(
    area: Rect,
    buf: &mut Buffer,
    view: &DashboardView<'_>,
    search_input: &mut ViInput,
    hyperlinks: &mut HyperlinkRegistry,
) -> Option<(u16, u16)> {
    if area.height < 4 || area.width < 20 {
        return None;
    }

    let search_height = if view.search_active { 3 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(search_height),
            Constraint::Min(1),
        ])
        .split(area);

    render_header(chunks[0], buf, view);

    let mut cursor_pos = None;
    if view.search_active && chunks[1].height >= 3 {
        let block = Block::default()
            .title(Span::styled(
                " Drive Search (type to filter · Enter: remote search / open URL · Esc: cancel) ",
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(chunks[1]);
        block.render(chunks[1], buf);
        cursor_pos = search_input.render(inner, buf, true);
    }

    let main_area = chunks[2];
    let show_detail = main_area.width >= 106;
    if show_detail {
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(66), Constraint::Percentage(34)])
            .split(main_area);
        render_file_list(split[0], buf, view, true, hyperlinks);
        render_detail_pane(split[1], buf, view, hyperlinks);
    } else {
        render_file_list(main_area, buf, view, false, hyperlinks);
    }

    cursor_pos
}

fn rounded_pill_spans(text: String, bg: Color, fg: Color) -> Vec<Span<'static>> {
    vec![
        Span::styled(PILL_LEFT, Style::default().fg(bg).bg(Color::Reset)),
        Span::styled(
            text,
            Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(PILL_RIGHT, Style::default().fg(bg).bg(Color::Reset)),
    ]
}

fn render_header(area: Rect, buf: &mut Buffer, view: &DashboardView<'_>) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::raw(" "));

    for (idx, tab) in DashboardTab::ALL.iter().enumerate() {
        let active = *tab == view.active_tab && view.active_search_query.is_none();
        let c = view.tab_counts[idx];
        let mut parts: Vec<String> = Vec::with_capacity(3);
        if c.attention > 0 {
            parts.push(format!("!{}", c.attention));
        }
        parts.push(c.open.to_string());
        if c.snoozed > 0 {
            parts.push(format!("\u{f04b2}{}", c.snoozed));
        }
        let label = format!("{} {} ({})", idx + 1, tab.label(), parts.join(" · "));
        if active {
            spans.extend(rounded_pill_spans(
                label,
                theme::MOCHA_BLUE,
                theme::MOCHA_CRUST,
            ));
        } else {
            spans.push(Span::styled(format!(" {label} "), theme::dim_style()));
        }
        spans.push(Span::raw(" "));
    }

    // Type filter badge: hidden when All, rounded pill when Docs or Sheets
    match view.type_filter {
        TypeFilter::All => {}
        TypeFilter::Docs => {
            spans.extend(rounded_pill_spans(
                "[T] Docs".to_string(),
                theme::MOCHA_SAPPHIRE,
                theme::MOCHA_CRUST,
            ));
            spans.push(Span::raw(" "));
        }
        TypeFilter::Sheets => {
            spans.extend(rounded_pill_spans(
                "[T] Sheets".to_string(),
                theme::MOCHA_GREEN,
                theme::MOCHA_CRUST,
            ));
            spans.push(Span::raw(" "));
        }
    }

    if let Some(q) = view.active_search_query {
        spans.extend(rounded_pill_spans(
            format!("/\"{q}\""),
            theme::MOCHA_YELLOW,
            theme::MOCHA_CRUST,
        ));
        spans.push(Span::raw(" "));
    }

    let left_line = Line::from(spans);
    Paragraph::new(left_line).render(Rect::new(area.x, area.y, area.width, 1), buf);

    // Right side: teal spinner while syncing + account/offline label
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if view.syncing {
        let frame = SPINNER_FRAMES[view.spinner_tick % SPINNER_FRAMES.len()];
        right_spans.push(Span::styled(
            format!("{frame} "),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if view.offline {
        right_spans.push(Span::styled(
            "OFFLINE ",
            theme::warning_style().add_modifier(Modifier::BOLD),
        ));
    } else if let Some(email) = view.user_email {
        right_spans.push(Span::styled(format!("{email} "), theme::dim_style()));
    }

    if !right_spans.is_empty() {
        let right_line = Line::from(right_spans);
        let rw = right_line.width() as u16;
        if rw < area.width {
            let rx = area.x + area.width.saturating_sub(rw);
            buf.set_line(rx, area.y, &right_line, rw);
        }
    }

    // Subtle divider rule on row 2
    if area.height >= 2 {
        let rule = "─".repeat(area.width as usize);
        Paragraph::new(Line::from(Span::styled(rule, theme::border_style())))
            .render(Rect::new(area.x, area.y + 1, area.width, 1), buf);
    }
}

fn render_file_list(
    area: Rect,
    buf: &mut Buffer,
    view: &DashboardView<'_>,
    show_detail_pane: bool,
    hyperlinks: &mut HyperlinkRegistry,
) {
    let inner = if show_detail_pane {
        let block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(theme::border_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(area);
        block.render(area, buf);
        inner
    } else {
        area
    };

    if view.rows.is_empty() {
        if view.syncing && view.active_search_query.is_none() {
            let frame = SPINNER_FRAMES[view.spinner_tick % SPINNER_FRAMES.len()];
            let line = Line::from(vec![
                Span::styled(
                    format!("{frame} "),
                    Style::default()
                        .fg(theme::MOCHA_TEAL)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Loading Google Docs & Sheets from Drive...",
                    Style::default().fg(theme::MOCHA_TEAL),
                ),
            ]);
            Paragraph::new(line).wrap(Wrap { trim: true }).render(
                Rect::new(
                    inner.x + 2,
                    inner.y + 1,
                    inner.width.saturating_sub(4),
                    inner.height.saturating_sub(2),
                ),
                buf,
            );
        } else {
            let msg = if view.active_search_query.is_some() || view.highlight_query.is_some() {
                "No matching Google Docs or Sheets found. Press Esc to clear search."
            } else {
                "No Google Docs or Sheets in this view yet. Press `n` to create or `R` to refresh."
            };
            Paragraph::new(Line::from(Span::styled(msg, theme::dim_style())))
                .wrap(Wrap { trim: true })
                .render(
                    Rect::new(
                        inner.x + 2,
                        inner.y + 1,
                        inner.width.saturating_sub(4),
                        inner.height.saturating_sub(2),
                    ),
                    buf,
                );
        }
        return;
    }

    let visible_height = inner.height as usize;
    let start = view.scroll.min(view.rows.len().saturating_sub(1));
    let mut y_offset = 0usize;

    for row_idx in start..view.rows.len() {
        if y_offset >= visible_height {
            break;
        }
        let row_rect = Rect::new(inner.x, inner.y + y_offset as u16, inner.width, 1);
        match &view.rows[row_idx] {
            DashboardRow::GroupHeader {
                group,
                count,
                collapsible,
                collapsed,
            } => {
                let selected = row_idx == view.cursor && *collapsible;
                let row_bg = if selected {
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                };
                let (badge_color, title_text) = match group {
                    TriageGroup::NeedsAttention => (theme::MOCHA_PEACH, "Needs My Attention"),
                    TriageGroup::Recent => (theme::MOCHA_BLUE, "Recently Viewed & Active"),
                    TriageGroup::Snoozed => (theme::MOCHA_MAUVE, "Other / Snoozed"),
                };
                let caret = if !collapsible {
                    "●"
                } else if *collapsed {
                    "▸"
                } else {
                    "▾"
                };
                let pointer = if selected { "▶ " } else { "  " };
                let line = Line::from(vec![
                    Span::styled(
                        pointer,
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{caret} {title_text} "),
                        Style::default()
                            .fg(badge_color)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("({count})"), theme::dim_style().bg(row_bg)),
                ]);
                Paragraph::new(line)
                    .style(Style::default().bg(row_bg))
                    .render(row_rect, buf);
                y_offset += 1;
            }
            DashboardRow::ZeroAttention => {
                let line = Line::from(vec![
                    Span::raw("    "),
                    Span::styled(
                        "\u{f00c} Zero Google Docs/Sheets needing your attention!",
                        Style::default().fg(theme::MOCHA_GREEN),
                    ),
                ]);
                Paragraph::new(line).render(row_rect, buf);
                y_offset += 1;
            }
            DashboardRow::File {
                file,
                group,
                comments,
                attention,
                snooze,
            } => {
                let is_cursor = row_idx == view.cursor;
                let is_marked = view.marked_ids.contains(&file.id);
                render_file_row(
                    row_rect,
                    buf,
                    file,
                    *group,
                    *comments,
                    *attention,
                    snooze.as_ref(),
                    is_cursor,
                    is_marked,
                    view.highlight_query,
                    view.now,
                    hyperlinks,
                );
                y_offset += 1;

                // Narrow-terminal (< 106 cols) 2nd-line snippet/preview fallback for selected row
                if !show_detail_pane && is_cursor && y_offset < visible_height {
                    let snippet_rect =
                        Rect::new(inner.x, inner.y + y_offset as u16, inner.width, 1);
                    render_narrow_snippet_row(
                        snippet_rect,
                        buf,
                        file,
                        *comments,
                        view.selected_comments,
                        view.now,
                    );
                    y_offset += 1;
                }
            }
        }
    }
}

fn render_narrow_snippet_row(
    area: Rect,
    buf: &mut Buffer,
    file: &DriveFile,
    comments: CommentSummary,
    selected_comments: &[DriveComment],
    now: DateTime<Utc>,
) {
    let snippet = selected_comments
        .iter()
        .find(|c| !c.deleted && !c.resolved)
        .map(|c| {
            format!(
                "{}: {}",
                c.author.display(),
                c.content.trim().replace('\n', " ")
            )
        })
        .unwrap_or_else(|| {
            format!(
                "{} · edited {} by {} · {} open comments",
                file.kind.label(),
                format_relative_time(file.modified_time, now),
                file.last_editor_label(),
                comments.open_count
            )
        });
    let avail = usize::from(area.width).saturating_sub(9);
    let line = Line::from(vec![
        Span::raw("         "),
        Span::styled(
            truncate_str(&snippet, avail),
            Style::default()
                .fg(theme::MOCHA_SUBTEXT0)
                .add_modifier(Modifier::ITALIC),
        ),
    ]);
    Paragraph::new(line).render(area, buf);
}

#[allow(clippy::too_many_arguments)]
fn render_file_row(
    area: Rect,
    buf: &mut Buffer,
    file: &DriveFile,
    group: TriageGroup,
    comments: CommentSummary,
    attention: FileAttentionInfo,
    snooze: Option<&SnoozeEntry>,
    is_cursor: bool,
    is_marked: bool,
    highlight_query: Option<&str>,
    now: DateTime<Utc>,
    hyperlinks: &mut HyperlinkRegistry,
) {
    // Cursor uses MOCHA_SURFACE0; TINT_SELECTION_BG is reserved strictly for multi-marked rows.
    let row_bg = if is_marked {
        theme::TINT_SELECTION_BG
    } else if is_cursor {
        theme::MOCHA_SURFACE0
    } else {
        Color::Reset
    };

    let kind_color = match file.kind {
        FileKind::Doc => theme::MOCHA_SAPPHIRE,
        FileKind::Sheet => theme::MOCHA_GREEN,
    };

    // Inline update reason badge(s)
    let mut reason_badges: Vec<(String, Color)> = Vec::new();
    if attention.unseen_for_you > 0 {
        let noun = if attention.unseen_for_you == 1 {
            "comment"
        } else {
            "comments"
        };
        reason_badges.push((
            format!("[\u{f0e5} {} {noun} for you]", attention.unseen_for_you),
            theme::MOCHA_YELLOW,
        ));
    }
    if attention.unseen_modified {
        reason_badges.push(("[\u{f040} modified]".to_string(), theme::MOCHA_SKY));
    }
    if attention.forced_unread {
        reason_badges.push(("[\u{f111} marked unread]".to_string(), theme::MOCHA_BLUE));
    }

    // Right metadata: comment icon, owner icon + name, time or snooze remaining
    let comment_str = if comments.open_count > 0 {
        format!("\u{f0e5} {}  ", comments.open_count)
    } else {
        String::new()
    };
    let comment_color = if comments.for_you_count > 0 || attention.unseen_for_you > 0 {
        theme::MOCHA_YELLOW
    } else {
        theme::MOCHA_SUBTEXT1
    };

    let owner_is_me = file.owned_by_me || file.last_editor_label() == "me";
    let owner_color = if owner_is_me {
        theme::MOCHA_GREEN
    } else {
        theme::MOCHA_SKY
    };
    let owner_name = truncate_str(file.last_editor_label(), 14);
    let owner_str = format!("\u{f007} {owner_name:<14}  ");

    let time_str = if let Some(entry) = snooze {
        format!("\u{f04b2} {:<5} ", entry.remaining_label(now))
    } else {
        format!("{:>6} ", format_relative_time(file.modified_time, now))
    };
    let time_color = if snooze.is_some() {
        theme::MOCHA_MAUVE
    } else {
        theme::MOCHA_OVERLAY1
    };

    let right_width = comment_str.width() + owner_str.width() + time_str.width();

    // Prefix columns: pointer(2) + mark(2) + unread(2) + star(2) + glyph(2) = 10
    let prefix_width = 10usize;
    let total_badges_w: usize = reason_badges.iter().map(|(b, _)| b.width() + 1).sum();
    let avail_center = (area.width as usize).saturating_sub(prefix_width + right_width + 1);

    let show_badges = avail_center > total_badges_w + 14;
    let badge_budget = if show_badges { total_badges_w } else { 0 };
    let avail_title = avail_center.saturating_sub(badge_budget).max(6);

    let title = truncate_str(&file.name, avail_title);
    let pad_len = avail_center.saturating_sub(title.width() + badge_budget);

    let link_tag = hyperlinks.register(file.web_url());
    let base_title_style = if group == TriageGroup::Snoozed {
        theme::dim_style().bg(row_bg).underline_color(link_tag)
    } else if is_cursor || attention.is_unread() {
        theme::text_style()
            .bg(row_bg)
            .add_modifier(Modifier::BOLD)
            .underline_color(link_tag)
    } else {
        theme::text_style().bg(row_bg).underline_color(link_tag)
    };
    let search_hi_style = Style::default()
        .fg(theme::MOCHA_CRUST)
        .bg(theme::MOCHA_YELLOW)
        .add_modifier(Modifier::BOLD)
        .underline_color(link_tag);

    let mut spans = vec![
        Span::styled(
            if is_cursor { "▶ " } else { "  " },
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if is_marked { "● " } else { "○ " },
            Style::default()
                .fg(if is_marked {
                    theme::MOCHA_GREEN
                } else {
                    theme::MOCHA_SURFACE2
                })
                .bg(row_bg),
        ),
        Span::styled(
            if attention.is_unread() {
                "\u{f111} "
            } else {
                "  "
            },
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if file.starred { "\u{f005} " } else { "  " },
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", file.kind.glyph()),
            Style::default().fg(kind_color).bg(row_bg),
        ),
    ];

    if let Some(q) = highlight_query.filter(|s| !s.trim().is_empty()) {
        spans.extend(highlight_search_spans(
            &title,
            q,
            base_title_style,
            search_hi_style,
        ));
    } else {
        spans.push(Span::styled(title, base_title_style));
    }

    if show_badges {
        for (badge, color) in reason_badges {
            spans.push(Span::styled(" ", Style::default().bg(row_bg)));
            spans.push(Span::styled(
                badge,
                Style::default()
                    .fg(color)
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }

    spans.push(Span::styled(
        " ".repeat(pad_len + 1),
        Style::default().bg(row_bg),
    ));

    if !comment_str.is_empty() {
        spans.push(Span::styled(
            comment_str,
            Style::default()
                .fg(comment_color)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        owner_str,
        Style::default().fg(owner_color).bg(row_bg),
    ));
    spans.push(Span::styled(
        time_str,
        Style::default().fg(time_color).bg(row_bg),
    ));

    Paragraph::new(Line::from(spans))
        .style(Style::default().bg(row_bg))
        .render(area, buf);
}

fn render_detail_pane(
    area: Rect,
    buf: &mut Buffer,
    view: &DashboardView<'_>,
    hyperlinks: &mut HyperlinkRegistry,
) {
    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    if inner.width < 12 || inner.height < 5 {
        return;
    }

    let Some(DashboardRow::File {
        file,
        comments,
        snooze,
        ..
    }) = view.rows.get(view.cursor)
    else {
        Paragraph::new(Line::from(Span::styled(
            "Select a Doc or Sheet to inspect metadata and open comments.",
            theme::dim_style(),
        )))
        .wrap(Wrap { trim: true })
        .render(inner, buf);
        return;
    };

    let kind_color = match file.kind {
        FileKind::Doc => theme::MOCHA_SAPPHIRE,
        FileKind::Sheet => theme::MOCHA_GREEN,
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut header_spans = rounded_pill_spans(
        format!("{} {}", file.kind.glyph(), file.kind.label()),
        kind_color,
        theme::MOCHA_CRUST,
    );
    if file.starred {
        header_spans.push(Span::raw(" "));
        header_spans.push(Span::styled(
            "\u{f005} Starred",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(header_spans));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        file.name.clone(),
        theme::text_style().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    lines.push(meta_line("Owner", file.owner_label()));
    lines.push(meta_line(
        "Modified",
        &format_relative_time(file.modified_time, view.now),
    ));
    lines.push(meta_line("Last by", file.last_editor_label()));
    if let Some(entry) = snooze {
        let wake_desc = match entry.wake_at {
            Some(w) => format!(
                "{} ({})",
                entry.remaining_label(view.now),
                w.format("%Y-%m-%d %H:%M UTC")
            ),
            None => "Indefinite (∞)".to_string(),
        };
        let wake_flag = if entry.wake_on_updates {
            "wakes on updates"
        } else {
            "stays snoozed on updates"
        };
        lines.push(meta_line("Snoozed", &format!("{wake_desc} · {wake_flag}")));
    }

    let url = file.web_url();
    let link_tag = hyperlinks.register(url);
    lines.push(Line::from(vec![
        Span::styled(format!("{:<10}", "Web link"), theme::dim_style()),
        Span::styled(
            "Open in Google Workspace ↗",
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::UNDERLINED)
                .underline_color(link_tag),
        ),
    ]));

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        format!(
            "OPEN COMMENTS ({} open · {} resolved)",
            comments.open_count, comments.resolved_count
        ),
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .add_modifier(Modifier::BOLD),
    )));

    let open_comments: Vec<&DriveComment> = view
        .selected_comments
        .iter()
        .filter(|c| !c.deleted && !c.resolved)
        .collect();

    if open_comments.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No open comments.",
            theme::dim_style(),
        )));
    } else {
        for comment in open_comments.iter().take(4) {
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("  ● ", Style::default().fg(theme::MOCHA_PEACH)),
                Span::styled(
                    comment.author.display().to_string(),
                    theme::text_style().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        " · {}",
                        format_relative_time(comment.latest_activity(), view.now)
                    ),
                    theme::dim_style(),
                ),
            ]));
            if let Some(quoted) = comment.quoted_text() {
                lines.push(Line::from(Span::styled(
                    format!(
                        "    “{}”",
                        truncate_str(quoted, inner.width.saturating_sub(8) as usize)
                    ),
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::ITALIC),
                )));
            }
            lines.push(Line::from(Span::styled(
                format!(
                    "    {}",
                    truncate_str(
                        comment.content.trim(),
                        inner.width.saturating_sub(6) as usize
                    )
                ),
                theme::text_style(),
            )));
            if !comment.replies.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("    ↳ {} replies", comment.replies.len()),
                    theme::dim_style(),
                )));
            }
        }
    }

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
}

fn meta_line(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<10}"), theme::dim_style()),
        Span::styled(value.to_string(), theme::text_style()),
    ])
}

pub(crate) fn truncate_str(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if s.width() <= max_cols {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max_cols {
            out.push('…');
            break;
        }
        out.push(ch);
        w += cw;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DriveCapabilities, DriveUser, MIME_GOOGLE_DOC, MIME_GOOGLE_SHEET};
    use chrono::Duration;

    fn sample_file(
        id: &str,
        name: &str,
        kind: FileKind,
        age_days: i64,
        other_edited: bool,
    ) -> DriveFile {
        let now = Utc::now();
        DriveFile {
            id: id.into(),
            name: name.into(),
            mime_type: match kind {
                FileKind::Doc => MIME_GOOGLE_DOC.into(),
                FileKind::Sheet => MIME_GOOGLE_SHEET.into(),
            },
            kind,
            modified_time: Some(now - Duration::days(age_days)),
            viewed_by_me_time: Some(now - Duration::days(age_days + 1)),
            shared_with_me_time: None,
            created_time: None,
            starred: false,
            shared: true,
            owned_by_me: true,
            owners: vec![],
            last_modifying_user: Some(DriveUser {
                display_name: if other_edited { "Bob" } else { "Me" }.into(),
                email_address: "u@example.com".into(),
                permission_id: "p".into(),
                me: !other_edited,
            }),
            web_view_link: None,
            parents: vec![],
            capabilities: DriveCapabilities::default(),
        }
    }

    #[test]
    fn thirty_day_cutoff_keeps_stale_docs_out_of_needs_attention() {
        let now = Utc::now();
        let files = vec![
            sample_file("fresh", "Fresh Spec", FileKind::Doc, 2, true),
            sample_file(
                "stale",
                "Old Spec With Unrelated Comment",
                FileKind::Doc,
                45,
                true,
            ),
            sample_file("snoozed", "Later Sheet", FileKind::Sheet, 1, true),
        ];
        let mut state = AppState::default();
        state.snooze("snoozed", Some(now + Duration::days(3)), true, None);
        state.collapsed_snoozed = false;

        let rows = build_triage_rows(
            &files,
            TypeFilter::All,
            None,
            &HashSet::new(),
            &|id| {
                if id == "stale" {
                    CommentSummary {
                        open_count: 5,
                        resolved_count: 0,
                        for_you_count: 0,
                    }
                } else {
                    CommentSummary::default()
                }
            },
            &|_| None,
            &state,
            None,
            now,
        );

        let fresh_row = rows
            .iter()
            .find(|r| r.file().is_some_and(|f| f.id == "fresh"));
        let stale_row = rows
            .iter()
            .find(|r| r.file().is_some_and(|f| f.id == "stale"));
        assert!(matches!(
            fresh_row,
            Some(DashboardRow::File {
                group: TriageGroup::NeedsAttention,
                ..
            })
        ));
        // Stale (>30d) doc with unrelated open comments must stay in Recent, NOT NeedsAttention!
        assert!(matches!(
            stale_row,
            Some(DashboardRow::File {
                group: TriageGroup::Recent,
                ..
            })
        ));
    }

    #[test]
    fn forced_unread_overrides_30d_staleness_and_search_expands_snoozed() {
        let now = Utc::now();
        let files = vec![
            sample_file("old_forced", "Old Important Doc", FileKind::Doc, 60, false),
            sample_file("snoozed", "Snoozed Budget Sheet", FileKind::Sheet, 2, false),
        ];
        let mut state = AppState::default();
        state.mark_unread("old_forced");
        state.snooze("snoozed", None, false, None);
        assert!(state.collapsed_snoozed); // collapsed by default

        // Without search: snoozed header present, snoozed file hidden
        let rows = build_triage_rows(
            &files,
            TypeFilter::All,
            None,
            &HashSet::new(),
            &|_| CommentSummary::default(),
            &|_| None,
            &state,
            None,
            now,
        );
        assert!(rows.iter().any(|r| matches!(
            r,
            DashboardRow::File { file, group: TriageGroup::NeedsAttention, .. } if file.id == "old_forced"
        )));
        assert!(!rows
            .iter()
            .any(|r| r.file().is_some_and(|f| f.id == "snoozed")));

        // With search: snoozed auto-expands!
        let search_rows = build_triage_rows(
            &files,
            TypeFilter::All,
            Some("Budget"),
            &HashSet::new(),
            &|_| CommentSummary::default(),
            &|_| None,
            &state,
            None,
            now,
        );
        assert!(search_rows
            .iter()
            .any(|r| r.file().is_some_and(|f| f.id == "snoozed")));

        // Remote fullText match whose title does NOT contain the query MUST still appear!
        let mut remote_ids = HashSet::new();
        remote_ids.insert("old_forced".to_string());
        let remote_rows = build_triage_rows(
            &files,
            TypeFilter::All,
            Some("body-only-keyword"),
            &remote_ids,
            &|_| CommentSummary::default(),
            &|_| None,
            &state,
            None,
            now,
        );
        assert!(remote_rows
            .iter()
            .any(|r| r.file().is_some_and(|f| f.id == "old_forced")));
        assert!(!remote_rows
            .iter()
            .any(|r| r.file().is_some_and(|f| f.id == "snoozed")));
    }
}
