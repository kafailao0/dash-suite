//! Shared Comments & Cell Notes sidebar + Comment/Reply composer modal for `DocPage` and `SheetPage`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap};

use crate::model::{format_relative_time, CommentFilter, CommentSort, DriveComment, DriveUser};
use crate::ui::dashboard::truncate_str;

/// A comment thread paired with its visual anchor line (Doc) or `(row, col)` (Sheet).
#[derive(Debug, Clone)]
pub struct DisplayComment {
    pub comment: DriveComment,
    pub anchor_order: Option<usize>,
    pub anchor_label: Option<String>,
}

/// Filter & sort comments for display in the sidebar.
pub fn filter_and_sort_comments(
    comments: &[DriveComment],
    anchors: &HashMap<String, usize>,
    anchor_labels: &HashMap<String, String>,
    filter: CommentFilter,
    sort: CommentSort,
    me: Option<&DriveUser>,
) -> Vec<DisplayComment> {
    if filter == CommentFilter::Hidden {
        return Vec::new();
    }

    let mut out: Vec<DisplayComment> = comments
        .iter()
        .filter(|c| !c.deleted)
        .filter(|c| match filter {
            CommentFilter::Open => !c.resolved,
            CommentFilter::OpenAndResolved => true,
            CommentFilter::ForYou => !c.resolved && c.is_for_user(me),
            CommentFilter::Hidden => false,
        })
        .map(|c| DisplayComment {
            anchor_order: anchors.get(&c.id).copied(),
            anchor_label: anchor_labels.get(&c.id).cloned(),
            comment: c.clone(),
        })
        .collect();

    match sort {
        CommentSort::DocumentOrder => {
            out.sort_by(|a, b| match (a.anchor_order, b.anchor_order) {
                (Some(la), Some(lb)) => la.cmp(&lb),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => b
                    .comment
                    .latest_activity()
                    .cmp(&a.comment.latest_activity()),
            });
        }
        CommentSort::Newest => {
            out.sort_by(|a, b| {
                b.comment
                    .latest_activity()
                    .cmp(&a.comment.latest_activity())
            });
        }
    }
    out
}

/// Render the synchronized Comments (and optional Sheet cell note) margin sidebar.
#[allow(clippy::too_many_arguments)]
pub fn render_comments_sidebar(
    area: Rect,
    buf: &mut Buffer,
    focused: bool,
    items: &[DisplayComment],
    selected_idx: usize,
    filter: CommentFilter,
    sort: CommentSort,
    show_suggestions_toggle: Option<bool>,
    active_cell_note: Option<(&str, &str)>,
    now: DateTime<Utc>,
) {
    let border_style = if focused {
        theme::focused_border_style()
    } else {
        theme::border_style()
    };

    let sugg_badge = match show_suggestions_toggle {
        Some(true) => " · Sugg:On",
        Some(false) => " · Sugg:Off",
        None => "",
    };
    let title = format!(
        " Comments ({}) [{} · {}{}] ",
        items.len(),
        filter.label(),
        sort.label(),
        sugg_badge
    );

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(Color::Reset));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width < 10 || inner.height < 2 {
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_w = inner.width.saturating_sub(2) as usize;

    // Optional Sheet Cell Note card at top of sidebar
    if let Some((cell_ref, note_text)) = active_cell_note {
        lines.push(Line::from(vec![Span::styled(
            format!(" 󰎞 CELL NOTE ({cell_ref}) "),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        )]));
        for nl in note_text.lines().take(5) {
            lines.push(Line::from(Span::styled(
                format!("  {}", truncate_str(nl, max_w)),
                theme::text_style(),
            )));
        }
        lines.push(Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            theme::border_style(),
        )));
    }

    if items.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  No matching comments.",
            theme::dim_style(),
        )));
        lines.push(Line::from(Span::styled(
            "  Press `c` (quoted) or `C` (doc-level) to add one.",
            theme::dim_style(),
        )));
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    }

    let mut selected_start_line = 0usize;
    for (idx, item) in items.iter().enumerate() {
        let is_selected = idx == selected_idx;
        if is_selected {
            selected_start_line = lines.len();
        }
        let c = &item.comment;
        let card_bg = if is_selected && focused {
            theme::TINT_SELECTION_BG
        } else if is_selected {
            theme::TINT_QUOTE_BG
        } else {
            Color::Reset
        };

        let status_span = if c.resolved {
            Span::styled(
                " ✓ RESOLVED ",
                Style::default().fg(theme::MOCHA_GREEN).bg(card_bg),
            )
        } else if let Some(lbl) = &item.anchor_label {
            Span::styled(
                format!(" ⚓ {lbl} "),
                Style::default().fg(theme::MOCHA_SAPPHIRE).bg(card_bg),
            )
        } else if item.anchor_order.is_some() {
            Span::styled(
                " ⚓ Anchored ",
                Style::default().fg(theme::MOCHA_SAPPHIRE).bg(card_bg),
            )
        } else {
            Span::styled(
                " ○ Doc-level ",
                Style::default().fg(theme::MOCHA_OVERLAY1).bg(card_bg),
            )
        };

        lines.push(Line::from(vec![
            Span::styled(
                if is_selected { "▸ " } else { "  " },
                theme::accent_style().bg(card_bg),
            ),
            Span::styled(
                c.author.display().to_string(),
                theme::text_style().bg(card_bg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · {}", format_relative_time(c.latest_activity(), now)),
                theme::dim_style().bg(card_bg),
            ),
            status_span,
        ]));

        if let Some(quoted) = c.quoted_text() {
            lines.push(Line::from(Span::styled(
                format!("  ┃ “{}”", truncate_str(quoted, max_w.saturating_sub(6))),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .bg(card_bg)
                    .add_modifier(Modifier::ITALIC),
            )));
        }

        for body_line in c.content.trim().lines() {
            lines.push(Line::from(Span::styled(
                format!("  {}", truncate_str(body_line, max_w)),
                theme::text_style().bg(card_bg),
            )));
        }

        for reply in &c.replies {
            if reply.deleted {
                continue;
            }
            let act_tag = match reply.action.as_deref() {
                Some("resolve") => " [resolved]",
                Some("reopen") => " [reopened]",
                _ => "",
            };
            lines.push(Line::from(vec![
                Span::styled("   ↳ ", Style::default().fg(theme::MOCHA_MAUVE).bg(card_bg)),
                Span::styled(
                    reply.author.display().to_string(),
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT1)
                        .bg(card_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    act_tag.to_string(),
                    Style::default().fg(theme::MOCHA_GREEN).bg(card_bg),
                ),
                Span::styled(
                    format!(" · {}", format_relative_time(reply.created_time, now)),
                    theme::dim_style().bg(card_bg),
                ),
            ]));
            if !reply.content.trim().is_empty() {
                lines.push(Line::from(Span::styled(
                    format!(
                        "     {}",
                        truncate_str(reply.content.trim(), max_w.saturating_sub(4))
                    ),
                    theme::subtext_style().bg(card_bg),
                )));
            }
        }

        lines.push(Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            theme::border_style(),
        )));
    }

    // Keep the selected comment card visible inside the sidebar viewport (never scroll past Cell Note when index 0)
    let scroll_y = if selected_idx == 0 {
        0
    } else {
        selected_start_line.saturating_sub(2) as u16
    };
    Paragraph::new(lines)
        .scroll((scroll_y, 0))
        .render(inner, buf);
}

// ---------------------------------------------------------------------------
// Comment / Reply / Edit Composer Modal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentModalKind {
    NewComment { quoted: Option<String> },
    Reply { comment_id: String, author: String },
    EditComment { comment_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentModalAction {
    None,
    Cancel,
    RequestDiscard,
    Submit {
        kind: CommentModalKind,
        content: String,
    },
}

#[derive(Debug, Clone)]
pub struct CommentComposerModal {
    pub open: bool,
    pub kind: CommentModalKind,
    pub input: ViInput,
}

impl Default for CommentComposerModal {
    fn default() -> Self {
        Self {
            open: false,
            kind: CommentModalKind::NewComment { quoted: None },
            input: ViInput::new(true, ViMode::Insert).with_placeholder("Write comment..."),
        }
    }
}

impl CommentComposerModal {
    pub fn open_new(&mut self, quoted: Option<String>) {
        self.open = true;
        self.kind = CommentModalKind::NewComment { quoted };
        self.input.clear();
        self.input.set_mode(ViMode::Insert);
    }

    pub fn open_reply(&mut self, comment_id: String, author: String) {
        self.open = true;
        self.kind = CommentModalKind::Reply { comment_id, author };
        self.input.clear();
        self.input.set_mode(ViMode::Insert);
    }

    pub fn open_edit(&mut self, comment_id: String, existing: &str) {
        self.open = true;
        self.kind = CommentModalKind::EditComment { comment_id };
        self.input.set_text(existing);
        self.input.set_mode(ViMode::Insert);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.input.clear();
    }

    pub fn has_draft(&self) -> bool {
        !self.input.text().trim().is_empty()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CommentModalAction {
        if !self.open {
            return CommentModalAction::None;
        }
        // Ctrl+Enter or Ctrl+S submits multi-line comment
        if (key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL))
            || (key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::CONTROL))
            || (key.code == KeyCode::Enter && self.input.mode() == ViMode::Normal)
        {
            let content = self.input.text().trim().to_string();
            if !content.is_empty() {
                let kind = self.kind.clone();
                self.open = false;
                return CommentModalAction::Submit { kind, content };
            }
            return CommentModalAction::None;
        }

        if key.code == KeyCode::Esc && self.input.mode() == ViMode::Normal {
            if self.has_draft() {
                return CommentModalAction::RequestDiscard;
            }
            self.open = false;
            return CommentModalAction::Cancel;
        }

        match self.input.handle_key(key) {
            ViAction::Escape => {
                if self.has_draft() {
                    CommentModalAction::RequestDiscard
                } else {
                    self.open = false;
                    CommentModalAction::Cancel
                }
            }
            _ => CommentModalAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let rect = centered_fixed_rect(68, 13, area);
        Clear.render(rect, buf);
        let title = match &self.kind {
            CommentModalKind::NewComment { quoted: Some(_) } => " New Quoted Comment ",
            CommentModalKind::NewComment { quoted: None } => " New Doc-Level Comment ",
            CommentModalKind::Reply { author, .. } => {
                return self.render_with_title(rect, buf, &format!(" Reply to {author} "));
            }
            CommentModalKind::EditComment { .. } => " Edit Comment ",
        };
        self.render_with_title(rect, buf, title)
    }

    fn render_with_title(
        &mut self,
        rect: Rect,
        buf: &mut Buffer,
        title: &str,
    ) -> Option<(u16, u16)> {
        let block = Block::default()
            .title(Span::styled(
                title.to_string(),
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 5 || inner.width < 16 {
            return None;
        }

        let mut y = inner.y;
        if let CommentModalKind::NewComment { quoted: Some(q) } = &self.kind {
            let preview = format!(
                "Quote: “{}”",
                truncate_str(q, inner.width.saturating_sub(12) as usize)
            );
            Paragraph::new(Line::from(Span::styled(
                preview,
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::ITALIC),
            )))
            .render(Rect::new(inner.x + 1, y, inner.width - 2, 1), buf);
            y += 2;
        }

        let input_h = inner.y + inner.height.saturating_sub(2) - y;
        let input_rect = Rect::new(inner.x + 1, y, inner.width - 2, input_h.max(1));
        let cursor = self.input.render(input_rect, buf, true);

        let hint = Line::from(Span::styled(
            "Ctrl+S / Normal+Enter: Post · Enter: Newline · Esc (Normal): Cancel",
            theme::dim_style(),
        ));
        Paragraph::new(hint).render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width - 2,
                1,
            ),
            buf,
        );

        cursor
    }
}
