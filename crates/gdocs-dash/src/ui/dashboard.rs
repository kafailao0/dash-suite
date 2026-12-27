//! Unified Google Docs & Sheets Dashboard (`DocList`) view with action-first triage grouping.

use chrono::{DateTime, Utc};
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
    format_relative_time, CommentSummary, DashboardTab, DriveComment, DriveFile, FileKind,
    TriageGroup, TypeFilter,
};

/// A flattened visual row in the grouped dashboard list.
#[derive(Debug, Clone)]
pub enum DashboardRow {
    GroupHeader {
        group: TriageGroup,
        count: usize,
    },
    File {
        file: Box<DriveFile>,
        group: TriageGroup,
        comments: CommentSummary,
        snooze_until: Option<DateTime<Utc>>,
    },
}

impl DashboardRow {
    pub fn file(&self) -> Option<&DriveFile> {
        match self {
            Self::File { file, .. } => Some(file.as_ref()),
            Self::GroupHeader { .. } => None,
        }
    }
}

/// Group & sort dashboard files into `NeedsAttention`, `Recent`, and `Snoozed` rows.
pub fn build_triage_rows(
    files: &[DriveFile],
    type_filter: TypeFilter,
    comment_summaries: &impl Fn(&str) -> CommentSummary,
    snooze_lookup: &impl Fn(&str) -> Option<DateTime<Utc>>,
    show_groups: bool,
) -> Vec<DashboardRow> {
    let mut needs_attention = Vec::new();
    let mut recent = Vec::new();
    let mut snoozed = Vec::new();

    for file in files {
        if !type_filter.matches(file.kind) {
            continue;
        }
        let comments = comment_summaries(&file.id);
        let wake = snooze_lookup(&file.id);
        if wake.is_some() {
            snoozed.push((file.clone(), comments, wake));
        } else if show_groups
            && (comments.open_count > 0 || comments.for_you_count > 0 || file.has_unread_activity())
        {
            needs_attention.push((file.clone(), comments, None));
        } else {
            recent.push((file.clone(), comments, None));
        }
    }

    // Prioritize items with @-mentions / open comments in Needs Attention, then recency.
    needs_attention.sort_by(|a, b| {
        b.1.for_you_count
            .cmp(&a.1.for_you_count)
            .then_with(|| b.1.open_count.cmp(&a.1.open_count))
            .then_with(|| b.0.modified_time.cmp(&a.0.modified_time))
    });
    recent.sort_by_key(|a| std::cmp::Reverse(a.0.modified_time));
    snoozed.sort_by_key(|a| a.2);

    let mut rows = Vec::new();
    if !needs_attention.is_empty() {
        rows.push(DashboardRow::GroupHeader {
            group: TriageGroup::NeedsAttention,
            count: needs_attention.len(),
        });
        for (file, comments, wake) in needs_attention {
            rows.push(DashboardRow::File {
                file: Box::new(file),
                group: TriageGroup::NeedsAttention,
                comments,
                snooze_until: wake,
            });
        }
    }
    if !recent.is_empty() {
        if show_groups {
            rows.push(DashboardRow::GroupHeader {
                group: TriageGroup::Recent,
                count: recent.len(),
            });
        }
        for (file, comments, wake) in recent {
            rows.push(DashboardRow::File {
                file: Box::new(file),
                group: TriageGroup::Recent,
                comments,
                snooze_until: wake,
            });
        }
    }
    if !snoozed.is_empty() {
        rows.push(DashboardRow::GroupHeader {
            group: TriageGroup::Snoozed,
            count: snoozed.len(),
        });
        for (file, comments, wake) in snoozed {
            rows.push(DashboardRow::File {
                file: Box::new(file),
                group: TriageGroup::Snoozed,
                comments,
                snooze_until: wake,
            });
        }
    }

    rows
}

/// View inputs passed to [`render_dashboard`].
pub struct DashboardView<'a> {
    pub active_tab: DashboardTab,
    pub type_filter: TypeFilter,
    pub search_active: bool,
    pub active_search_query: Option<&'a str>,
    pub rows: &'a [DashboardRow],
    pub cursor: usize,
    pub scroll: usize,
    pub selected_comments: &'a [DriveComment],
    pub user_email: Option<&'a str>,
    pub offline: bool,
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
            .title(" Drive Search (Enter: search · Esc: cancel) ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::accent_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(chunks[1]);
        block.render(chunks[1], buf);
        cursor_pos = search_input.render(inner, buf, true);
    }

    let main_area = chunks[2];
    if main_area.width >= 106 {
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(66), Constraint::Percentage(34)])
            .split(main_area);
        render_file_list(split[0], buf, view);
        render_detail_pane(split[1], buf, view, hyperlinks);
    } else {
        render_file_list(main_area, buf, view);
    }

    cursor_pos
}

fn render_header(area: Rect, buf: &mut Buffer, view: &DashboardView<'_>) {
    let mut spans = vec![
        Span::styled(
            " gdocs-dash ",
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];

    for (idx, tab) in DashboardTab::ALL.iter().enumerate() {
        let active = *tab == view.active_tab && view.active_search_query.is_none();
        let label = format!(" {} {} ", idx + 1, tab.label());
        if active {
            spans.push(Span::styled(
                label,
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(theme::TINT_ACTIVE_TAB_BG)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(label, theme::dim_style()));
        }
        spans.push(Span::raw(" "));
    }

    let filter_color = match view.type_filter {
        TypeFilter::All => theme::MOCHA_LAVENDER,
        TypeFilter::Docs => theme::MOCHA_BLUE,
        TypeFilter::Sheets => theme::MOCHA_GREEN,
    };
    spans.push(Span::styled(
        format!(" [T: {}] ", view.type_filter.label()),
        Style::default()
            .fg(filter_color)
            .add_modifier(Modifier::BOLD),
    ));

    if let Some(q) = view.active_search_query {
        spans.push(Span::styled(
            format!(" /\"{q}\" "),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let right_text = if view.offline {
        "OFFLINE ".to_string()
    } else if let Some(email) = view.user_email {
        format!("{email} ")
    } else {
        String::new()
    };

    let left_line = Line::from(spans);
    Paragraph::new(left_line).render(Rect::new(area.x, area.y, area.width, 1), buf);

    if !right_text.is_empty() {
        let rw = right_text.width() as u16;
        if rw < area.width {
            let rx = area.x + area.width.saturating_sub(rw);
            let style = if view.offline {
                theme::warning_style().add_modifier(Modifier::BOLD)
            } else {
                theme::dim_style()
            };
            Paragraph::new(Line::from(Span::styled(right_text, style)))
                .render(Rect::new(rx, area.y, rw, 1), buf);
        }
    }

    // Subtle divider rule on row 2
    if area.height >= 2 {
        let rule = "─".repeat(area.width as usize);
        Paragraph::new(Line::from(Span::styled(rule, theme::border_style())))
            .render(Rect::new(area.x, area.y + 1, area.width, 1), buf);
    }
}

fn render_file_list(area: Rect, buf: &mut Buffer, view: &DashboardView<'_>) {
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(theme::border_style())
        .style(Style::default().bg(Color::Reset));
    let inner = if area.width >= 60 {
        block.inner(area)
    } else {
        area
    };
    if area.width >= 60 {
        block.render(area, buf);
    }

    if view.rows.is_empty() {
        let msg = if view.active_search_query.is_some() {
            "No matching Google Docs or Sheets found. Press Esc to clear search."
        } else {
            "No Google Docs or Sheets in this view yet. Press `n` to create or `r` to refresh."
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
        return;
    }

    let visible_height = inner.height as usize;
    let start = view.scroll.min(view.rows.len().saturating_sub(1));
    let end = (start + visible_height).min(view.rows.len());

    for (offset, row_idx) in (start..end).enumerate() {
        let row_rect = Rect::new(inner.x, inner.y + offset as u16, inner.width, 1);
        match &view.rows[row_idx] {
            DashboardRow::GroupHeader { group, count } => {
                let (badge_color, icon) = match group {
                    TriageGroup::NeedsAttention => (theme::MOCHA_PEACH, "●"),
                    TriageGroup::Recent => (theme::MOCHA_SUBTEXT0, "○"),
                    TriageGroup::Snoozed => (theme::MOCHA_MAUVE, "◷"),
                };
                let line = Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        format!("{icon} {} ", group.title()),
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("({count})"), theme::dim_style()),
                ]);
                Paragraph::new(line).render(row_rect, buf);
            }
            DashboardRow::File {
                file,
                group,
                comments,
                snooze_until,
            } => {
                let selected = row_idx == view.cursor;
                render_file_row(
                    row_rect,
                    buf,
                    file,
                    *group,
                    *comments,
                    *snooze_until,
                    selected,
                    view.now,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_file_row(
    area: Rect,
    buf: &mut Buffer,
    file: &DriveFile,
    group: TriageGroup,
    comments: CommentSummary,
    snooze_until: Option<DateTime<Utc>>,
    selected: bool,
    now: DateTime<Utc>,
) {
    let row_bg = if selected {
        theme::TINT_SELECTION_BG
    } else {
        Color::Reset
    };

    let (kind_color, kind_tag) = match file.kind {
        FileKind::Doc => (theme::MOCHA_BLUE, "DOC"),
        FileKind::Sheet => (theme::MOCHA_GREEN, "SHT"),
    };

    let comment_badge = if comments.for_you_count > 0 {
        format!(" @{} ", comments.for_you_count)
    } else if comments.open_count > 0 {
        format!(" 󰆈 {} ", comments.open_count)
    } else {
        String::new()
    };

    let right_time = if let Some(wake) = snooze_until {
        format!("◷ {}", wake.format("%b %d %H:%M"))
    } else {
        format_relative_time(file.modified_time, now)
    };
    let owner = truncate_str(file.last_editor_label(), 16);
    let right_meta = format!("{owner:>16}  {right_time:>6} ");
    let right_width = right_meta.width() + comment_badge.width();

    // Reserve prefix: pointer(2) + star(2) + kind(4) + space(1) = 9
    let prefix_width = 9usize;
    let avail_title = (area.width as usize)
        .saturating_sub(prefix_width + right_width + 1)
        .max(8);
    let title = truncate_str(&file.name, avail_title);
    let pad_len = avail_title.saturating_sub(title.width());

    let title_style = if group == TriageGroup::Snoozed {
        theme::dim_style().bg(row_bg)
    } else if selected || file.has_unread_activity() || comments.for_you_count > 0 {
        theme::text_style().bg(row_bg).add_modifier(Modifier::BOLD)
    } else {
        theme::text_style().bg(row_bg)
    };

    let mut spans = vec![
        Span::styled(
            if selected { "▸ " } else { "  " },
            theme::accent_style().bg(row_bg),
        ),
        Span::styled(
            if file.starred { "★ " } else { "  " },
            Style::default().fg(theme::MOCHA_YELLOW).bg(row_bg),
        ),
        Span::styled(
            format!("{kind_tag} "),
            Style::default()
                .fg(kind_color)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(title, title_style),
        Span::styled(" ".repeat(pad_len + 1), Style::default().bg(row_bg)),
    ];

    if !comment_badge.is_empty() {
        let badge_style = if comments.for_you_count > 0 {
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_PEACH)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme::MOCHA_MAUVE)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD)
        };
        spans.push(Span::styled(comment_badge, badge_style));
    }

    spans.push(Span::styled(right_meta, theme::dim_style().bg(row_bg)));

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
        snooze_until,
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
        FileKind::Doc => theme::MOCHA_BLUE,
        FileKind::Sheet => theme::MOCHA_GREEN,
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {} ", file.kind.label()),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(kind_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        if file.starred {
            Span::styled("★ Starred", Style::default().fg(theme::MOCHA_YELLOW))
        } else {
            Span::raw("")
        },
    ]));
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
    if let Some(wake) = snooze_until {
        lines.push(meta_line(
            "Snoozed",
            &wake.format("%Y-%m-%d %H:%M UTC").to_string(),
        ));
    }

    let url = file.web_url();
    let link_tag = hyperlinks.register(url.clone());
    lines.push(Line::from(vec![
        Span::styled(format!("{:<10}", "Web link"), theme::dim_style()),
        Span::styled(
            "Open in Google Workspace ↗",
            theme::accent_style()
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
            .fg(theme::MOCHA_MAUVE)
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
                    format!(
                        "    └ {} repl{}",
                        comment.replies.len(),
                        if comment.replies.len() == 1 {
                            "y"
                        } else {
                            "ies"
                        }
                    ),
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

pub fn truncate_str(s: &str, max_width: usize) -> String {
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max_width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DriveCapabilities, MIME_GOOGLE_DOC, MIME_GOOGLE_SHEET};
    use chrono::Duration;

    fn sample_file(id: &str, kind: FileKind, age_hours: i64) -> DriveFile {
        DriveFile {
            id: id.into(),
            name: format!("File {id}"),
            mime_type: match kind {
                FileKind::Doc => MIME_GOOGLE_DOC.into(),
                FileKind::Sheet => MIME_GOOGLE_SHEET.into(),
            },
            kind,
            modified_time: Some(Utc::now() - Duration::hours(age_hours)),
            viewed_by_me_time: Some(Utc::now()),
            shared_with_me_time: None,
            created_time: None,
            starred: false,
            shared: false,
            owned_by_me: true,
            owners: vec![],
            last_modifying_user: None,
            web_view_link: None,
            parents: vec![],
            capabilities: DriveCapabilities::default(),
        }
    }

    #[test]
    fn triage_groups_attention_recent_and_snoozed() {
        let files = vec![
            sample_file("d1", FileKind::Doc, 3),
            sample_file("s1", FileKind::Sheet, 1),
            sample_file("d2", FileKind::Doc, 2),
        ];
        let rows = build_triage_rows(
            &files,
            TypeFilter::All,
            &|id| {
                if id == "d1" {
                    CommentSummary {
                        open_count: 2,
                        resolved_count: 0,
                        for_you_count: 1,
                    }
                } else {
                    CommentSummary::default()
                }
            },
            &|id| {
                if id == "d2" {
                    Some(Utc::now() + Duration::hours(4))
                } else {
                    None
                }
            },
            true,
        );

        let file_ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| r.file().map(|f| f.id.as_str()))
            .collect();
        assert_eq!(file_ids, vec!["d1", "s1", "d2"]);
    }
}
