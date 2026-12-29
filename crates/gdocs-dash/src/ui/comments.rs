//! Comments & Cell Notes sidebar (word-wrapped, collapsible cards, pure tall-thread scroll,
//! message stepping, search highlighting), Comment Filter & Sort Modal (`C`),
//! Comment Post Picker (`i`), Confirmation Modal (`D`/`X`), and Comment/Reply Composer.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent};
use dash_ui::modals::{centered_fixed_rect, highlight_search_spans};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ai::{AiComposerKind, AiComposerModal, AiThread};
use crate::model::{
    format_relative_time, CommentBaseFilter, CommentFilterConfig, CommentSort, DriveComment,
    DriveUser,
};

/// Optional `✦ AI` threads and inline `✦ Ask AI` / `✦ Follow up` composer state passed to the
/// Comments sidebar renderer on `DocPage` and `SheetPage`.
pub struct AiSidebarContext<'a> {
    pub threads: &'a [AiThread],
    pub focused_thread_id: Option<&'a str>,
    pub inline_composer: Option<&'a mut AiComposerModal>,
    pub spinner_tick: usize,
}

/// Maximum rendered lines per comment/reply body before truncating with `[e] expand`.
const LONG_MESSAGE_LINE_CAP: usize = 12;

/// A comment thread paired with its visual anchor line (Doc) or `(row, col)` (Sheet) and stable `#N`.
#[derive(Debug, Clone)]
pub struct DisplayComment {
    pub comment: DriveComment,
    pub thread_number: usize,
    pub anchor_order: Option<usize>,
    pub anchor_label: Option<String>,
    /// Tab index where this comment's quote matched (if multi-tab doc).
    pub anchor_tab_idx: Option<usize>,
    pub is_for_you: bool,
}

/// Filter & sort comments for `DocPage` using orthogonal [`CommentFilterConfig`].
#[allow(clippy::too_many_arguments)]
pub fn filter_and_sort_doc_comments(
    comments: &[DriveComment],
    active_tab_anchors: &HashMap<String, usize>,
    all_tab_anchors: &HashMap<String, usize>,
    active_tab: usize,
    multi_tab: bool,
    cfg: CommentFilterConfig,
    me: Option<&DriveUser>,
) -> Vec<DisplayComment> {
    if cfg.base == CommentBaseFilter::Hidden {
        return Vec::new();
    }

    let mut out: Vec<DisplayComment> = comments
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.deleted)
        .filter(|(_, c)| match cfg.base {
            CommentBaseFilter::OpenOnly => !c.resolved,
            CommentBaseFilter::OpenAndResolved => true,
            CommentBaseFilter::Hidden => false,
        })
        .filter(|(_, c)| !cfg.for_you_only || c.is_for_user(me))
        .filter(|(_, c)| {
            if !multi_tab || cfg.all_tabs {
                return true;
            }
            // Show comments anchored on active tab OR unanchored (doc-level)
            match all_tab_anchors.get(&c.id) {
                Some(&tab_idx) => tab_idx == active_tab,
                None => true,
            }
        })
        .map(|(i, c)| {
            let line = active_tab_anchors.get(&c.id).copied();
            let tab_idx = all_tab_anchors.get(&c.id).copied();
            DisplayComment {
                thread_number: i + 1,
                anchor_order: line,
                anchor_label: line.map(|l| format!("L{}", l + 1)),
                anchor_tab_idx: tab_idx,
                is_for_you: c.is_for_user(me),
                comment: c.clone(),
            }
        })
        .collect();

    sort_display_comments(&mut out, cfg.sort);
    out
}

fn sort_display_comments(out: &mut [DisplayComment], sort: CommentSort) {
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
}

/// Word-wrap `text` cleanly into lines of at most `max_width` display columns (NEVER truncates!).
pub fn wrap_comment_text(text: &str, max_width: usize) -> Vec<String> {
    let w = max_width.max(4);
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in raw_line.split_inclusive(char::is_whitespace) {
            let trimmed = word.trim_end();
            let word_w = word.width();
            if cur_w > 0 && cur_w + trimmed.width() > w {
                out.push(cur.trim_end().to_string());
                cur.clear();
                cur_w = 0;
            }
            if word_w <= w {
                cur.push_str(word);
                cur_w += word_w;
            } else {
                for ch in word.chars() {
                    let cw = ch.width().unwrap_or(0);
                    if cur_w + cw > w && !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        cur_w = 0;
                    }
                    cur.push(ch);
                    cur_w += cw;
                }
            }
        }
        if !cur.trim_end().is_empty() || out.is_empty() {
            out.push(cur.trim_end().to_string());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Interactive state for the `DocPage` Comments margin sidebar (pure scrolling, collapsing,
/// message stepping, long-message expand, and in-comments search).
#[derive(Debug, Clone, Default)]
pub struct CommentsSidebarState {
    pub scroll: usize,
    pub total_lines: usize,
    pub view_height: usize,
    /// `(start_line, end_line_exclusive)` per displayed thread index.
    pub thread_line_ranges: Vec<(usize, usize)>,
    /// Explicitly folded open thread IDs.
    pub folded_open_ids: HashSet<String>,
    /// Explicitly unfolded resolved thread IDs.
    pub unfolded_resolved_ids: HashSet<String>,
    /// Focused message index inside the selected thread (`0` = root comment, `1..` = non-deleted replies).
    pub selected_msg_idx: usize,
    /// True once the user explicitly stepped to a message via `n`/`p` in the current thread.
    pub msg_explicitly_focused: bool,
    /// Pending scroll-to-selected trigger consumed by `render_doc_comments_sidebar` after computing ranges!
    pub pending_scroll_to_selected: bool,
    /// Pending scroll-to-focused-`✦ AI`-thread trigger consumed by `render_doc_comments_sidebar`!
    pub pending_scroll_to_ai: bool,
    /// Expanded long message keys (`"{comment_id}:root"` or `"{comment_id}:{reply_id}"`).
    pub expanded_msg_keys: HashSet<String>,
    /// Active search query inside the Comments column.
    pub search_query: Option<String>,
}

impl CommentsSidebarState {
    pub fn is_thread_collapsed(&self, item: &DisplayComment, _is_selected: bool) -> bool {
        // Search auto-expands matching threads!
        if let Some(q) = &self.search_query {
            if comment_matches_query(&item.comment, q) {
                return false;
            }
        }
        if item.comment.resolved {
            // Resolved threads auto-collapsed unless explicitly unfolded (e.g. via J/K or `t`/`T`)
            !self.unfolded_resolved_ids.contains(&item.comment.id)
        } else {
            self.folded_open_ids.contains(&item.comment.id)
        }
    }

    pub fn toggle_thread_fold(&mut self, item: &DisplayComment, is_selected: bool) {
        if item.comment.resolved {
            if self.unfolded_resolved_ids.contains(&item.comment.id) {
                self.unfolded_resolved_ids.remove(&item.comment.id);
            } else {
                self.unfolded_resolved_ids.insert(item.comment.id.clone());
            }
        } else if self.folded_open_ids.contains(&item.comment.id) {
            self.folded_open_ids.remove(&item.comment.id);
        } else {
            let _ = is_selected;
            self.folded_open_ids.insert(item.comment.id.clone());
        }
    }

    pub fn expand_thread(&mut self, item: &DisplayComment) {
        if item.comment.resolved {
            self.unfolded_resolved_ids.insert(item.comment.id.clone());
        } else {
            self.folded_open_ids.remove(&item.comment.id);
        }
    }

    pub fn toggle_all_folds(&mut self, items: &[DisplayComment]) {
        let any_expanded = items.iter().any(|it| !self.is_thread_collapsed(it, false));
        if any_expanded {
            self.unfolded_resolved_ids.clear();
            for it in items {
                if !it.comment.resolved {
                    self.folded_open_ids.insert(it.comment.id.clone());
                }
            }
        } else {
            self.folded_open_ids.clear();
            for it in items {
                if it.comment.resolved {
                    self.unfolded_resolved_ids.insert(it.comment.id.clone());
                }
            }
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max_scroll = self.total_lines.saturating_sub(self.view_height.max(1));
        if delta >= 0 {
            self.scroll = self.scroll.saturating_add(delta as usize).min(max_scroll);
        } else {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
        }
    }

    pub fn scroll_to_thread(&mut self, idx: usize) {
        if let Some(&(start, _)) = self.thread_line_ranges.get(idx) {
            self.scroll = start.saturating_sub(1);
        }
    }

    pub fn scroll_to_thread_edge(&mut self, idx: usize, bottom: bool) {
        if let Some(&(start, end)) = self.thread_line_ranges.get(idx) {
            if bottom {
                let target = end.saturating_sub(self.view_height.max(1));
                self.scroll = target.max(start);
            } else {
                self.scroll = start;
            }
        }
    }

    pub fn msg_count(comment: &DriveComment) -> usize {
        1 + comment.replies.iter().filter(|r| !r.deleted).count()
    }

    pub fn step_message(&mut self, comment: &DriveComment, forward: bool) {
        let total = Self::msg_count(comment);
        if total == 0 {
            self.selected_msg_idx = 0;
            self.msg_explicitly_focused = true;
            return;
        }
        if forward {
            self.selected_msg_idx = (self.selected_msg_idx + 1) % total;
        } else {
            self.selected_msg_idx = (self.selected_msg_idx + total - 1) % total;
        }
        self.msg_explicitly_focused = true;
    }

    pub fn toggle_expand_focused_msg(&mut self, comment: &DriveComment) {
        let key = self.focused_msg_key(comment);
        if !self.expanded_msg_keys.remove(&key) {
            self.expanded_msg_keys.insert(key);
        }
    }

    pub fn toggle_expand_all_msgs(&mut self, comment: &DriveComment) {
        let mut keys = vec![format!("{}:root", comment.id)];
        for r in comment.replies.iter().filter(|r| !r.deleted) {
            keys.push(format!("{}:{}", comment.id, r.id));
        }
        let all_expanded = keys.iter().all(|k| self.expanded_msg_keys.contains(k));
        if all_expanded {
            for k in keys {
                self.expanded_msg_keys.remove(&k);
            }
        } else {
            for k in keys {
                self.expanded_msg_keys.insert(k);
            }
        }
    }

    fn focused_msg_key(&self, comment: &DriveComment) -> String {
        if self.selected_msg_idx == 0 {
            format!("{}:root", comment.id)
        } else {
            let replies: Vec<_> = comment.replies.iter().filter(|r| !r.deleted).collect();
            replies
                .get(self.selected_msg_idx - 1)
                .map(|r| format!("{}:{}", comment.id, r.id))
                .unwrap_or_else(|| format!("{}:root", comment.id))
        }
    }
}

pub fn comment_matches_query(c: &DriveComment, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return false;
    }
    if c.content.to_ascii_lowercase().contains(&q)
        || c.author.display().to_ascii_lowercase().contains(&q)
        || c.quoted_text()
            .is_some_and(|qt| qt.to_ascii_lowercase().contains(&q))
    {
        return true;
    }
    c.replies.iter().any(|r| {
        !r.deleted
            && (r.content.to_ascii_lowercase().contains(&q)
                || r.author.display().to_ascii_lowercase().contains(&q))
    })
}

#[derive(Debug, Clone, Copy)]
struct InlineComposerLayout {
    start_line: usize,
    end_line: usize,
    input_start_line: usize,
    input_h: usize,
    inner_w: usize,
}

fn push_inline_composer_box(
    lines: &mut Vec<Line<'static>>,
    body_width: u16,
    comp: &CommentComposerModal,
    is_reply_attached: bool,
    parent_selected: bool,
    max_input_h: usize,
) -> InlineComposerLayout {
    let outer_w = usize::from(body_width).saturating_sub(2).max(12);
    let inner_w = outer_w.saturating_sub(4).max(8);
    let border_st = Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset);
    let title_st = Style::default()
        .fg(theme::MOCHA_BLUE)
        .bg(Color::Reset)
        .add_modifier(Modifier::BOLD);

    let start_line = lines.len();

    // Top border with rail attachment (`┠─ ` / `├─ `) for replies or rounded `╭─ ` for new comments
    let (left_prefix, title_raw) = match &comp.kind {
        CommentModalKind::Reply { author, .. } => {
            let prefix = if is_reply_attached {
                if parent_selected {
                    " ┠─ "
                } else {
                    " ├─ "
                }
            } else {
                " ╭─ "
            };
            (prefix, format!("Reply to {author}"))
        }
        CommentModalKind::NewComment { quoted: Some(_) } => (" ╭─ ", "New Comment".to_string()),
        CommentModalKind::NewComment { quoted: None } => (" ╭─ ", "New Doc Comment".to_string()),
        _ => (" ╭─ ", "Comment".to_string()),
    };

    let max_title_w = outer_w.saturating_sub(6).max(4);
    let title = truncate_inline_text(&title_raw, max_title_w);
    let used_top = 3 + title.width() + 2; // `╭─ ` (3 cols after leading space) + title + ` ╮` (2 cols)
    let top_dashes = outer_w.saturating_sub(used_top);
    lines.push(Line::from(vec![
        Span::styled(left_prefix, border_st),
        Span::styled(title, title_st),
        Span::styled(format!(" {}╮", "─".repeat(top_dashes)), border_st),
    ]));

    // Optional quoted anchor preview for NewComment
    if let CommentModalKind::NewComment { quoted: Some(q) } = &comp.kind {
        let q_lines = wrap_comment_text(&format!("“{q}”"), inner_w.saturating_sub(2).max(4));
        let show_n = q_lines.len().min(2);
        for (i, ql) in q_lines.iter().take(show_n).enumerate() {
            let mut text = ql.clone();
            if i + 1 == show_n && q_lines.len() > show_n {
                text = truncate_inline_text(&format!("{text}…"), inner_w.saturating_sub(2).max(4));
            }
            let pad = inner_w.saturating_sub(2 + text.width());
            lines.push(Line::from(vec![
                Span::styled(" │ ", border_st),
                Span::styled("▎", Style::default().fg(theme::MOCHA_SURFACE2)),
                Span::styled(
                    text,
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::ITALIC),
                ),
                Span::raw(" ".repeat(pad + 1)),
                Span::styled(" │", border_st),
            ]));
        }
    }

    // Reserve editable ViInput viewport rows
    let wrapped_len = comp.input.wrap_lines(inner_w).len().max(1);
    let input_h = (wrapped_len + 1).clamp(3, 6).min(max_input_h.max(1));
    let input_start_line = lines.len();
    for _ in 0..input_h {
        lines.push(Line::from(vec![
            Span::styled(" │ ", border_st),
            Span::raw(" ".repeat(inner_w)),
            Span::styled(" │", border_st),
        ]));
    }

    // Bottom border with concise C-↵ footer hint
    let hint_raw = if outer_w >= 24 {
        "C-↵ Post · Esc×2"
    } else {
        "C-↵ · Esc×2"
    };
    let hint = truncate_inline_text(hint_raw, outer_w.saturating_sub(6).max(4));
    let used_bot = 3 + hint.width() + 2;
    let bot_dashes = outer_w.saturating_sub(used_bot);
    lines.push(Line::from(vec![
        Span::styled(" ╰─ ", border_st),
        Span::styled(hint, theme::dim_style()),
        Span::styled(format!(" {}╯", "─".repeat(bot_dashes)), border_st),
    ]));

    let end_line = lines.len();
    InlineComposerLayout {
        start_line,
        end_line,
        input_start_line,
        input_h,
        inner_w,
    }
}

fn truncate_inline_text(s: &str, max_width: usize) -> String {
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max_width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

fn push_inline_ai_composer_box(
    lines: &mut Vec<Line<'static>>,
    body_width: u16,
    comp: &AiComposerModal,
    is_follow_up_attached: bool,
    parent_focused: bool,
    max_input_h: usize,
) -> InlineComposerLayout {
    let outer_w = usize::from(body_width).saturating_sub(2).max(12);
    let inner_w = outer_w.saturating_sub(4).max(8);
    let border_st = Style::default().fg(theme::MOCHA_MAUVE).bg(Color::Reset);
    let title_st = Style::default()
        .fg(theme::MOCHA_MAUVE)
        .bg(Color::Reset)
        .add_modifier(Modifier::BOLD);

    let start_line = lines.len();
    let model_short = truncate_inline_text(comp.active_model_label(), 14);
    let (left_prefix, title_raw) = match &comp.kind {
        AiComposerKind::FollowUp { .. } => {
            let prefix = if is_follow_up_attached {
                if parent_focused {
                    " ┠─ "
                } else {
                    " ├─ "
                }
            } else {
                " ╭─ "
            };
            (prefix, format!("✦ Follow up [{model_short}]"))
        }
        AiComposerKind::NewQuestion { .. } => (" ╭─ ", format!("✦ Ask AI [{model_short}]")),
    };

    let max_title_w = outer_w.saturating_sub(6).max(4);
    let title = truncate_inline_text(&title_raw, max_title_w);
    let used_top = 3 + title.width() + 2;
    let top_dashes = outer_w.saturating_sub(used_top);
    lines.push(Line::from(vec![
        Span::styled(left_prefix, border_st),
        Span::styled(title, title_st),
        Span::styled(format!(" {}╮", "─".repeat(top_dashes)), border_st),
    ]));

    if let AiComposerKind::NewQuestion {
        anchor_quote: Some(q),
    } = &comp.kind
    {
        let q_lines = wrap_comment_text(&format!("“{q}”"), inner_w.saturating_sub(2).max(4));
        let show_n = q_lines.len().min(2);
        for (i, ql) in q_lines.iter().take(show_n).enumerate() {
            let mut text = ql.clone();
            if i + 1 == show_n && q_lines.len() > show_n {
                text = truncate_inline_text(&format!("{text}…"), inner_w.saturating_sub(2).max(4));
            }
            let pad = inner_w.saturating_sub(2 + text.width());
            lines.push(Line::from(vec![
                Span::styled(" │ ", border_st),
                Span::styled("▎", Style::default().fg(theme::MOCHA_SURFACE2)),
                Span::styled(
                    text,
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::ITALIC),
                ),
                Span::raw(" ".repeat(pad + 1)),
                Span::styled(" │", border_st),
            ]));
        }
    }

    let wrapped_len = comp.input.wrap_lines(inner_w).len().max(1);
    let input_h = (wrapped_len + 1).clamp(3, 6).min(max_input_h.max(1));
    let input_start_line = lines.len();
    for _ in 0..input_h {
        lines.push(Line::from(vec![
            Span::styled(" │ ", border_st),
            Span::raw(" ".repeat(inner_w)),
            Span::styled(" │", border_st),
        ]));
    }

    let hint_raw = if outer_w >= 30 {
        "C-↵ Ask · C-o Model · Esc×2"
    } else {
        "C-↵ Ask · Esc×2"
    };
    let hint = truncate_inline_text(hint_raw, outer_w.saturating_sub(6).max(4));
    let used_bot = 3 + hint.width() + 2;
    let bot_dashes = outer_w.saturating_sub(used_bot);
    lines.push(Line::from(vec![
        Span::styled(" ╰─ ", border_st),
        Span::styled(hint, theme::dim_style()),
        Span::styled(format!(" {}╯", "─".repeat(bot_dashes)), border_st),
    ]));

    let end_line = lines.len();
    InlineComposerLayout {
        start_line,
        end_line,
        input_start_line,
        input_h,
        inner_w,
    }
}

/// Render the frameless, word-wrapped, collapsible Comments sidebar for `DocPage` and `SheetPage`.
///
/// When `inline_composer` is `Some(comp)` with `comp.open && comp.supports_inline()`, docks the
/// New Comment / Reply composer inline in the sidebar stream, plus inline `✦ AI` threads.
#[allow(clippy::too_many_arguments)]
pub fn render_doc_comments_sidebar(
    area: Rect,
    buf: &mut Buffer,
    focused: bool,
    items: &[DisplayComment],
    selected_idx: usize,
    cfg: CommentFilterConfig,
    sidebar: &mut CommentsSidebarState,
    now: DateTime<Utc>,
    inline_composer: Option<&mut CommentComposerModal>,
    ai: Option<AiSidebarContext<'_>>,
) -> Option<(u16, u16)> {
    if area.width < 12 || area.height < 3 {
        return None;
    }

    let inline_composer = inline_composer.filter(|c| c.open && c.supports_inline());
    let (ai_threads, focused_ai_id, ai_inline_composer, ai_spinner_tick) = match ai {
        Some(ctx) => (
            ctx.threads,
            ctx.focused_thread_id,
            ctx.inline_composer.filter(|c| c.open),
            ctx.spinner_tick,
        ),
        None => (&[][..], None, None, 0),
    };

    // 1-row frameless header bar
    let header_rect = Rect::new(area.x, area.y, area.width, 1);
    let body_rect = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    sidebar.view_height = usize::from(body_rect.height);

    let header_color = if ai_inline_composer.is_some() || focused_ai_id.is_some() {
        theme::MOCHA_MAUVE
    } else if focused || inline_composer.is_some() {
        theme::MOCHA_BLUE
    } else {
        theme::MOCHA_SUBTEXT0
    };
    let mut header_spans = vec![
        Span::styled(
            format!(" \u{f0e5} Comments ({}) ", items.len()),
            Style::default()
                .fg(header_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("[{} · {}]", cfg.summary_label(), cfg.sort.label()),
            theme::dim_style(),
        ),
    ];
    if !ai_threads.is_empty() {
        header_spans.push(Span::styled(
            format!(" · ✦ AI ({})", ai_threads.len()),
            Style::default()
                .fg(theme::MOCHA_MAUVE)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(q) = &sidebar.search_query {
        header_spans.push(Span::raw(" "));
        header_spans.push(Span::styled(
            format!("/{q}"),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }
    Paragraph::new(Line::from(header_spans)).render(header_rect, buf);

    if items.is_empty()
        && inline_composer.is_none()
        && ai_threads.is_empty()
        && ai_inline_composer.is_none()
    {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled("  No matching comments.", theme::dim_style())),
            Line::from(Span::styled(
                "  Press `c` to comment, `q` to ask ✦ AI, or `C` for filter.",
                theme::dim_style(),
            )),
        ];
        Paragraph::new(empty)
            .wrap(Wrap { trim: false })
            .render(body_rect, buf);
        sidebar.total_lines = 3;
        sidebar.thread_line_ranges.clear();
        return None;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(items.len());
    let mut composer_layout: Option<InlineComposerLayout> = None;
    let mut ai_composer_layout: Option<InlineComposerLayout> = None;
    let max_input_h = usize::from(body_rect.height).saturating_sub(5).max(1);
    let rail_w = 3usize;
    let content_w = usize::from(body_rect.width)
        .saturating_sub(rail_w + 1)
        .max(8);

    // Dock `✦ Ask AI` inline composer at the top of the sidebar stream
    if let Some(ref comp) = ai_inline_composer {
        if matches!(comp.kind, AiComposerKind::NewQuestion { .. }) {
            let layout = push_inline_ai_composer_box(
                &mut lines,
                body_rect.width,
                comp,
                false,
                false,
                max_input_h,
            );
            ai_composer_layout = Some(layout);
            lines.push(Line::from(""));
        }
    }

    let ai_follow_up_target: Option<String> =
        ai_inline_composer.as_ref().and_then(|c| match &c.kind {
            AiComposerKind::FollowUp { thread_id, .. } => Some(thread_id.clone()),
            _ => None,
        });

    // Render `✦ AI` threads (newest-first, purple `MOCHA_MAUVE` rail)
    const AI_SPIN: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let mut focused_ai_range: Option<(usize, usize)> = None;
    for t in ai_threads {
        let ai_start = lines.len();
        let is_focused = focused_ai_id == Some(t.id.as_str());
        let rail_sym = if is_focused { " ┃ " } else { " │ " };
        let rail_st = Style::default()
            .fg(theme::MOCHA_MAUVE)
            .add_modifier(if is_focused {
                Modifier::BOLD
            } else {
                Modifier::empty()
            });
        let head_bg = if is_focused && focused {
            theme::MOCHA_SURFACE0
        } else {
            Color::Reset
        };

        let mut head = vec![
            Span::styled(rail_sym, rail_st.bg(head_bg)),
            Span::styled(
                if is_focused { "▶ " } else { "" },
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .bg(head_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "✦ AI",
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .bg(head_bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(ref m) = t.model {
            head.push(Span::styled(
                format!(" [{}]", truncate_inline_text(m, 14)),
                theme::dim_style().bg(head_bg),
            ));
        }
        if t.running {
            let spin = AI_SPIN[ai_spinner_tick % AI_SPIN.len()];
            head.push(Span::styled(
                format!(" {spin} streaming"),
                Style::default()
                    .fg(theme::MOCHA_PEACH)
                    .bg(head_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            head.push(Span::styled(
                format!(" · {}", format_relative_time(Some(t.updated_at), now)),
                theme::dim_style().bg(head_bg),
            ));
            if t.conversation_id.is_some() && is_focused {
                head.push(Span::styled(
                    " · r/w/W/D",
                    Style::default().fg(theme::MOCHA_OVERLAY1).bg(head_bg),
                ));
            }
        }
        lines.push(Line::from(head).style(Style::default().bg(head_bg)));

        if let Some(ref quote) = t.anchor_quote {
            for ql in wrap_comment_text(&format!("“{quote}”"), content_w.saturating_sub(3))
                .into_iter()
                .take(2)
            {
                lines.push(Line::from(vec![
                    Span::styled(rail_sym, rail_st),
                    Span::styled("▎", Style::default().fg(theme::MOCHA_SURFACE2)),
                    Span::styled(
                        ql,
                        Style::default()
                            .fg(theme::MOCHA_SUBTEXT0)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
        }

        for turn in &t.turns {
            for (i, ql) in wrap_comment_text(&turn.question, content_w.saturating_sub(3))
                .into_iter()
                .enumerate()
            {
                let pref = if i == 0 { "Q: " } else { "   " };
                lines.push(Line::from(vec![
                    Span::styled(rail_sym, rail_st),
                    Span::styled(
                        pref,
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(ql, theme::text_style().add_modifier(Modifier::BOLD)),
                ]));
            }
            for al in wrap_comment_text(turn.answer.trim(), content_w.saturating_sub(1)) {
                lines.push(Line::from(vec![
                    Span::styled(rail_sym, rail_st),
                    Span::styled(al, theme::subtext_style()),
                ]));
            }
        }

        if let Some(ref pq) = t.pending_question {
            for (i, ql) in wrap_comment_text(pq, content_w.saturating_sub(3))
                .into_iter()
                .enumerate()
            {
                let pref = if i == 0 { "Q: " } else { "   " };
                lines.push(Line::from(vec![
                    Span::styled(rail_sym, rail_st),
                    Span::styled(
                        pref,
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(ql, theme::text_style().add_modifier(Modifier::BOLD)),
                ]));
            }
        }

        if t.running {
            if !t.streaming_buffer.is_empty() {
                for sl in wrap_comment_text(&t.streaming_buffer, content_w.saturating_sub(1)) {
                    lines.push(Line::from(vec![
                        Span::styled(rail_sym, rail_st),
                        Span::styled(sl, theme::text_style()),
                    ]));
                }
            } else {
                let spin = AI_SPIN[ai_spinner_tick % AI_SPIN.len()];
                lines.push(Line::from(vec![
                    Span::styled(rail_sym, rail_st),
                    Span::styled(format!("{spin} Thinking..."), theme::dim_style()),
                ]));
            }
        }

        if let Some(ref err) = t.error {
            for el in wrap_comment_text(err, content_w.saturating_sub(1)) {
                lines.push(Line::from(vec![
                    Span::styled(rail_sym, rail_st),
                    Span::styled(el, theme::error_style()),
                ]));
            }
        }

        if ai_follow_up_target.as_deref() == Some(t.id.as_str()) {
            if let Some(ref comp) = ai_inline_composer {
                let layout = push_inline_ai_composer_box(
                    &mut lines,
                    body_rect.width,
                    comp,
                    true,
                    is_focused,
                    max_input_h,
                );
                ai_composer_layout = Some(layout);
            }
        }

        lines.push(Line::from(""));
        if is_focused {
            focused_ai_range = Some((ai_start, lines.len()));
        }
    }

    // Dock NewComment inline at the top of the comments stream
    if let Some(ref comp) = inline_composer {
        if matches!(comp.kind, CommentModalKind::NewComment { .. }) {
            let layout = push_inline_composer_box(
                &mut lines,
                body_rect.width,
                comp,
                false,
                false,
                max_input_h,
            );
            composer_layout = Some(layout);
            lines.push(Line::from(""));
        }
    }

    let reply_target_id: Option<String> =
        inline_composer.as_ref().and_then(|comp| match &comp.kind {
            CommentModalKind::Reply { comment_id, .. } => Some(comment_id.clone()),
            _ => None,
        });

    let needle = sidebar.search_query.as_deref().unwrap_or("");
    let hi_style = Style::default()
        .fg(theme::MOCHA_CRUST)
        .bg(theme::MOCHA_YELLOW)
        .add_modifier(Modifier::BOLD);

    for (idx, item) in items.iter().enumerate() {
        let start_line = lines.len();
        let is_selected = idx == selected_idx;
        let c = &item.comment;
        let resolved = c.resolved;
        let is_reply_parent = reply_target_id.as_deref() == Some(c.id.as_str());
        let collapsed = !is_reply_parent && sidebar.is_thread_collapsed(item, is_selected);

        let (rail_sym, rail_color) = if is_selected {
            (" ┃ ", theme::MOCHA_BLUE)
        } else if resolved {
            (" │ ", theme::MOCHA_SURFACE2)
        } else {
            (" │ ", theme::MOCHA_PEACH)
        };
        let rail_span = |bg: Color| -> Span<'static> {
            let mut st = Style::default().fg(rail_color).bg(bg);
            if is_selected {
                st = st.add_modifier(Modifier::BOLD);
            }
            Span::styled(rail_sym, st)
        };

        let text_base = if resolved {
            Style::default().fg(theme::MOCHA_SUBTEXT0)
        } else {
            theme::text_style()
        };
        let meta_base = if resolved {
            Style::default().fg(theme::MOCHA_OVERLAY1)
        } else {
            theme::dim_style()
        };
        let status_icon = if resolved {
            Span::styled("\u{f00c} ", Style::default().fg(theme::MOCHA_GREEN))
        } else {
            Span::styled("\u{f0e5} ", Style::default().fg(theme::MOCHA_YELLOW))
        };

        let active_replies: Vec<_> = c.replies.iter().filter(|r| !r.deleted).collect();

        if collapsed {
            // Collapsed card: unique participants + latest timestamp + `+N` replies + one-line preview
            let mut participants: Vec<String> = Vec::new();
            let push_unique = |list: &mut Vec<String>, name: &str| {
                if !list.iter().any(|x| x == name) {
                    list.push(name.to_string());
                }
            };
            push_unique(&mut participants, c.author.display());
            for r in &active_replies {
                push_unique(&mut participants, r.author.display());
            }
            let who = participants.join(", ");
            let mut head = vec![
                rail_span(Color::Reset),
                Span::styled("▸ ", Style::default().fg(theme::MOCHA_OVERLAY1)),
                status_icon,
                Span::styled(
                    format!("#{} ", item.thread_number),
                    Style::default()
                        .fg(if resolved {
                            theme::MOCHA_OVERLAY1
                        } else {
                            theme::MOCHA_YELLOW
                        })
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            if item.is_for_you && !resolved {
                head.push(Span::styled(
                    "\u{f0f3} ",
                    Style::default().fg(theme::MOCHA_YELLOW),
                ));
            }
            head.push(Span::styled(
                format!("\u{f007} {who}"),
                text_base.add_modifier(Modifier::BOLD),
            ));
            head.push(Span::styled(
                format!(" · {}", format_relative_time(c.latest_activity(), now)),
                meta_base,
            ));
            if !active_replies.is_empty() {
                head.push(Span::styled(
                    format!(" +{}", active_replies.len()),
                    Style::default().fg(theme::MOCHA_MAUVE),
                ));
            }
            lines.push(Line::from(head));

            let preview_raw = c.content.trim().replace('\n', " ");
            let preview_wrapped = wrap_comment_text(&preview_raw, content_w.saturating_sub(2));
            if let Some(first) = preview_wrapped.first() {
                let mut pspans = vec![rail_span(Color::Reset), Span::raw("  ")];
                pspans.extend(highlight_search_spans(first, needle, meta_base, hi_style));
                lines.push(Line::from(pspans));
            }
        } else {
            // Expanded card: original author + created_time + wrapped quote + root body + replies
            let root_focused = is_selected && focused && sidebar.selected_msg_idx == 0;
            let root_bg = if root_focused {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };

            let mut head = vec![
                rail_span(root_bg),
                Span::styled(
                    if root_focused { "▶ " } else { "  " },
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .bg(root_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                status_icon,
                Span::styled(
                    format!("#{} ", item.thread_number),
                    Style::default()
                        .fg(if resolved {
                            theme::MOCHA_OVERLAY1
                        } else {
                            theme::MOCHA_YELLOW
                        })
                        .bg(root_bg)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            if item.is_for_you && !resolved {
                head.push(Span::styled(
                    "\u{f0f3} ",
                    Style::default().fg(theme::MOCHA_YELLOW).bg(root_bg),
                ));
            }
            head.push(Span::styled(
                format!("\u{f007} {}", c.author.display()),
                text_base.bg(root_bg).add_modifier(Modifier::BOLD),
            ));
            head.push(Span::styled(
                format!(
                    " · {}",
                    format_relative_time(c.created_time.or(c.modified_time), now)
                ),
                meta_base.bg(root_bg),
            ));
            if let Some(lbl) = &item.anchor_label {
                head.push(Span::styled(
                    format!(" · {lbl}"),
                    Style::default().fg(theme::MOCHA_SAPPHIRE).bg(root_bg),
                ));
            }
            lines.push(Line::from(head).style(Style::default().bg(root_bg)));

            // Word-wrapped quoted text
            if let Some(quoted) = c.quoted_text() {
                let q_lines =
                    wrap_comment_text(&format!("“{quoted}”"), content_w.saturating_sub(3));
                for ql in q_lines {
                    let mut qspans = vec![
                        rail_span(Color::Reset),
                        Span::styled("  ▎", Style::default().fg(theme::MOCHA_SURFACE2)),
                    ];
                    qspans.extend(highlight_search_spans(
                        &ql,
                        needle,
                        Style::default()
                            .fg(theme::MOCHA_SUBTEXT0)
                            .add_modifier(Modifier::ITALIC),
                        hi_style,
                    ));
                    lines.push(Line::from(qspans));
                }
            }

            // Word-wrapped root comment body (12-line cap unless expanded or matches search)
            let root_key = format!("{}:root", c.id);
            let root_wrapped = wrap_comment_text(c.content.trim(), content_w.saturating_sub(2));
            let root_expanded = sidebar.expanded_msg_keys.contains(&root_key)
                || (!needle.is_empty()
                    && c.content
                        .to_ascii_lowercase()
                        .contains(&needle.to_ascii_lowercase()));
            let root_limit = if root_expanded || root_wrapped.len() <= LONG_MESSAGE_LINE_CAP {
                root_wrapped.len()
            } else {
                LONG_MESSAGE_LINE_CAP
            };
            for bl in &root_wrapped[..root_limit] {
                let mut bspans = vec![
                    rail_span(root_bg),
                    Span::styled("  ", Style::default().bg(root_bg)),
                ];
                bspans.extend(highlight_search_spans(
                    bl,
                    needle,
                    text_base.bg(root_bg),
                    hi_style,
                ));
                lines.push(Line::from(bspans).style(Style::default().bg(root_bg)));
            }
            if root_wrapped.len() > root_limit {
                let rem = root_wrapped.len() - root_limit;
                lines.push(Line::from(vec![
                    rail_span(root_bg),
                    Span::styled(
                        format!("  ▸ {rem} more lines [e] expand"),
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .bg(root_bg)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }

            // Replies (word-wrapped, `n`/`p` selectable)
            for (r_idx, reply) in active_replies.iter().enumerate() {
                let msg_pos = r_idx + 1;
                let r_focused = is_selected && focused && sidebar.selected_msg_idx == msg_pos;
                let r_bg = if r_focused {
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                };

                let act_tag = match reply.action.as_deref() {
                    Some("resolve") => " [resolved]",
                    Some("reopen") => " [reopened]",
                    _ => "",
                };
                lines.push(
                    Line::from(vec![
                        rail_span(r_bg),
                        Span::styled(
                            if r_focused { "▶ " } else { "  " },
                            Style::default()
                                .fg(theme::MOCHA_BLUE)
                                .bg(r_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            "\u{f112} ",
                            Style::default().fg(theme::MOCHA_MAUVE).bg(r_bg),
                        ),
                        Span::styled(
                            reply.author.display().to_string(),
                            Style::default()
                                .fg(if resolved {
                                    theme::MOCHA_SUBTEXT0
                                } else {
                                    theme::MOCHA_SUBTEXT1
                                })
                                .bg(r_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            act_tag.to_string(),
                            Style::default().fg(theme::MOCHA_GREEN).bg(r_bg),
                        ),
                        Span::styled(
                            format!(" · {}", format_relative_time(reply.created_time, now)),
                            meta_base.bg(r_bg),
                        ),
                    ])
                    .style(Style::default().bg(r_bg)),
                );

                if !reply.content.trim().is_empty() {
                    let r_key = format!("{}:{}", c.id, reply.id);
                    let r_wrapped =
                        wrap_comment_text(reply.content.trim(), content_w.saturating_sub(4));
                    let r_expanded = sidebar.expanded_msg_keys.contains(&r_key)
                        || (!needle.is_empty()
                            && reply
                                .content
                                .to_ascii_lowercase()
                                .contains(&needle.to_ascii_lowercase()));
                    let r_limit = if r_expanded || r_wrapped.len() <= LONG_MESSAGE_LINE_CAP {
                        r_wrapped.len()
                    } else {
                        LONG_MESSAGE_LINE_CAP
                    };
                    for rl in &r_wrapped[..r_limit] {
                        let mut rspans = vec![
                            rail_span(r_bg),
                            Span::styled("    ", Style::default().bg(r_bg)),
                        ];
                        rspans.extend(highlight_search_spans(
                            rl,
                            needle,
                            if resolved {
                                meta_base.bg(r_bg)
                            } else {
                                theme::subtext_style().bg(r_bg)
                            },
                            hi_style,
                        ));
                        lines.push(Line::from(rspans).style(Style::default().bg(r_bg)));
                    }
                    if r_wrapped.len() > r_limit {
                        let rem = r_wrapped.len() - r_limit;
                        lines.push(Line::from(vec![
                            rail_span(r_bg),
                            Span::styled(
                                format!("    ▸ {rem} more lines [e] expand"),
                                Style::default()
                                    .fg(theme::MOCHA_BLUE)
                                    .bg(r_bg)
                                    .add_modifier(Modifier::ITALIC),
                            ),
                        ]));
                    }
                }
            }
        }

        // Attach inline Reply composer directly below the parent comment card (seamless rail)
        if is_reply_parent {
            if let Some(ref comp) = inline_composer {
                let layout = push_inline_composer_box(
                    &mut lines,
                    body_rect.width,
                    comp,
                    true,
                    is_selected,
                    max_input_h,
                );
                composer_layout = Some(layout);
            }
        }

        // Clean 1-line breathing space between cards (NO `─────` dividers!)
        lines.push(Line::from(""));
        ranges.push((start_line, lines.len()));
    }

    // Fallback if reply target was not in currently displayed items
    if composer_layout.is_none() {
        if let Some(ref comp) = inline_composer {
            let layout = push_inline_composer_box(
                &mut lines,
                body_rect.width,
                comp,
                false,
                false,
                max_input_h,
            );
            composer_layout = Some(layout);
            lines.push(Line::from(""));
        }
    }

    sidebar.total_lines = lines.len();
    sidebar.thread_line_ranges = ranges;
    let view_h = sidebar.view_height.max(1);
    let active_layout = ai_composer_layout.or(composer_layout);
    if sidebar.pending_scroll_to_ai && active_layout.is_none() {
        sidebar.pending_scroll_to_ai = false;
        if let Some((start, _end)) = focused_ai_range {
            sidebar.scroll = start.saturating_sub(1);
        }
    } else if sidebar.pending_scroll_to_selected && active_layout.is_none() {
        sidebar.pending_scroll_to_selected = false;
        sidebar.scroll_to_thread(selected_idx);
    }
    let max_scroll = sidebar.total_lines.saturating_sub(view_h);
    if let Some(layout) = active_layout {
        sidebar.pending_scroll_to_selected = false;
        if layout.end_line > sidebar.scroll + view_h {
            sidebar.scroll = layout.end_line.saturating_sub(view_h);
        }
        if layout.start_line < sidebar.scroll {
            sidebar.scroll = layout.start_line;
        }
    }
    sidebar.scroll = sidebar.scroll.min(max_scroll);

    Paragraph::new(lines)
        .scroll((sidebar.scroll as u16, 0))
        .render(body_rect, buf);

    if let (Some(comp), Some(layout)) = (ai_inline_composer, ai_composer_layout) {
        let vis_start = layout.input_start_line.max(sidebar.scroll);
        let vis_end = (layout.input_start_line + layout.input_h).min(sidebar.scroll + view_h);
        if vis_end > vis_start {
            let input_rect = Rect::new(
                body_rect.x + 3,
                body_rect.y + (vis_start - sidebar.scroll) as u16,
                layout.inner_w as u16,
                (vis_end - vis_start) as u16,
            );
            return comp.input.render(input_rect, buf, !comp.model_picker_open);
        }
    }

    if let (Some(comp), Some(layout)) = (inline_composer, composer_layout) {
        let vis_start = layout.input_start_line.max(sidebar.scroll);
        let vis_end = (layout.input_start_line + layout.input_h).min(sidebar.scroll + view_h);
        if vis_end > vis_start {
            let input_rect = Rect::new(
                body_rect.x + 3,
                body_rect.y + (vis_start - sidebar.scroll) as u16,
                layout.inner_w as u16,
                (vis_end - vis_start) as u16,
            );
            return comp.input.render(input_rect, buf, true);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Comment Filter & Sort Modal (`C` on DocPage)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CommentFilterCounts {
    pub open_only: usize,
    pub open_and_resolved: usize,
    pub for_you: usize,
    pub all_tabs: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CommentFilterModal {
    pub open: bool,
    pub multi_tab: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentFilterModalAction {
    None,
    Close,
    Updated(CommentFilterConfig),
}

impl CommentFilterModal {
    pub fn open_for(&mut self, multi_tab: bool) {
        self.open = true;
        self.multi_tab = multi_tab;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        mut cfg: CommentFilterConfig,
    ) -> CommentFilterModalAction {
        if !self.open {
            return CommentFilterModalAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('C') | KeyCode::Enter => {
                self.open = false;
                CommentFilterModalAction::Close
            }
            KeyCode::Char('o') => {
                cfg.base = CommentBaseFilter::OpenOnly;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('r') => {
                cfg.base = CommentBaseFilter::OpenAndResolved;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('h') => {
                cfg.base = CommentBaseFilter::Hidden;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('f') => {
                cfg.for_you_only = !cfg.for_you_only;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('a') if self.multi_tab => {
                cfg.all_tabs = !cfg.all_tabs;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('e') => {
                cfg.hide_suggested_edits = !cfg.hide_suggested_edits;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('n') => {
                cfg.sort = CommentSort::Newest;
                CommentFilterModalAction::Updated(cfg)
            }
            KeyCode::Char('d') => {
                cfg.sort = CommentSort::DocumentOrder;
                CommentFilterModalAction::Updated(cfg)
            }
            _ => CommentFilterModalAction::None,
        }
    }

    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        cfg: CommentFilterConfig,
        counts: CommentFilterCounts,
    ) {
        if !self.open {
            return;
        }
        let h = if self.multi_tab { 16 } else { 15 };
        let rect = centered_fixed_rect(54, h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " \u{f0e5} Comment Filter & Sort ",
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

        let radio = |active: bool| -> Span<'static> {
            if active {
                Span::styled(
                    "(●) ",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled("( ) ", theme::dim_style())
            }
        };
        let check = |active: bool| -> Span<'static> {
            if active {
                Span::styled(
                    "[x] ",
                    Style::default()
                        .fg(theme::MOCHA_GREEN)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled("[ ] ", theme::dim_style())
            }
        };

        let mut lines = vec![
            Line::from(Span::styled("Visibility", theme::heading_style())),
            Line::from(vec![
                Span::styled("  [o] ", theme::key_hint_style()),
                radio(cfg.base == CommentBaseFilter::OpenOnly),
                Span::styled("Open only ", theme::text_style()),
                Span::styled(format!("({})", counts.open_only), theme::dim_style()),
            ]),
            Line::from(vec![
                Span::styled("  [r] ", theme::key_hint_style()),
                radio(cfg.base == CommentBaseFilter::OpenAndResolved),
                Span::styled("Open + Resolved ", theme::text_style()),
                Span::styled(
                    format!("({})", counts.open_and_resolved),
                    theme::dim_style(),
                ),
            ]),
            Line::from(vec![
                Span::styled("  [h] ", theme::key_hint_style()),
                radio(cfg.base == CommentBaseFilter::Hidden),
                Span::styled("Hidden", theme::text_style()),
            ]),
            Line::from(""),
            Line::from(Span::styled("Options", theme::heading_style())),
            Line::from(vec![
                Span::styled("  [f] ", theme::key_hint_style()),
                check(cfg.for_you_only),
                Span::styled("For you ", theme::text_style()),
                Span::styled(format!("({})", counts.for_you), theme::dim_style()),
            ]),
        ];
        if self.multi_tab {
            lines.push(Line::from(vec![
                Span::styled("  [a] ", theme::key_hint_style()),
                check(cfg.all_tabs),
                Span::styled("All tabs ", theme::text_style()),
                Span::styled(format!("({})", counts.all_tabs), theme::dim_style()),
            ]));
        }
        lines.push(Line::from(vec![
            Span::styled("  [e] ", theme::key_hint_style()),
            check(cfg.hide_suggested_edits),
            Span::styled("Hide suggested edits", theme::text_style()),
        ]));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Sort Order",
            theme::heading_style(),
        )));
        lines.push(Line::from(vec![
            Span::styled("  [n] ", theme::key_hint_style()),
            radio(cfg.sort == CommentSort::Newest),
            Span::styled("Newest first", theme::text_style()),
            Span::raw("    "),
            Span::styled("[d] ", theme::key_hint_style()),
            radio(cfg.sort == CommentSort::DocumentOrder),
            Span::styled("Document order", theme::text_style()),
        ]));

        Paragraph::new(lines).render(
            Rect::new(
                inner.x + 1,
                inner.y,
                inner.width.saturating_sub(2),
                inner.height.saturating_sub(1),
            ),
            buf,
        );
        Paragraph::new(Line::from(Span::styled(
            "Keys apply live · ↵ / Esc / C: Close",
            theme::dim_style(),
        )))
        .render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width.saturating_sub(2),
                1,
            ),
            buf,
        );
    }
}

// ---------------------------------------------------------------------------
// Comment Post Picker Modal (`i` when multiple editable posts by you exist)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditablePost {
    pub comment_id: String,
    pub reply_id: Option<String>,
    pub preview: String,
    pub full_content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentPostPickerAction {
    None,
    Cancel,
    Pick(EditablePost),
}

#[derive(Debug, Clone, Default)]
pub struct CommentPostPickerModal {
    pub open: bool,
    pub posts: Vec<EditablePost>,
    pub cursor: usize,
}

impl CommentPostPickerModal {
    pub fn open_with(&mut self, posts: Vec<EditablePost>) {
        self.open = true;
        self.posts = posts;
        self.cursor = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CommentPostPickerAction {
        if !self.open {
            return CommentPostPickerAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open = false;
                CommentPostPickerAction::Cancel
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.posts.is_empty() {
                    self.cursor = (self.cursor + 1) % self.posts.len();
                }
                CommentPostPickerAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if !self.posts.is_empty() {
                    self.cursor = (self.cursor + self.posts.len() - 1) % self.posts.len();
                }
                CommentPostPickerAction::None
            }
            KeyCode::Char(c @ '1'..='9') => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(p) = self.posts.get(idx).cloned() {
                    self.open = false;
                    CommentPostPickerAction::Pick(p)
                } else {
                    CommentPostPickerAction::None
                }
            }
            KeyCode::Enter => {
                self.open = false;
                if let Some(p) = self.posts.get(self.cursor).cloned() {
                    CommentPostPickerAction::Pick(p)
                } else {
                    CommentPostPickerAction::Cancel
                }
            }
            _ => CommentPostPickerAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let h = (self.posts.len() as u16 + 5).clamp(7, 16);
        let rect = centered_fixed_rect(64, h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " Select Post to Edit ",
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

        let mut lines = Vec::new();
        for (i, p) in self.posts.iter().enumerate() {
            let sel = i == self.cursor;
            let bg = if sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            let kind_lbl = if p.reply_id.is_some() {
                "Reply  "
            } else {
                "Comment"
            };
            lines.push(
                Line::from(vec![
                    Span::styled(
                        if sel { "▶ " } else { "  " },
                        Style::default()
                            .fg(theme::MOCHA_BLUE)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("[{}] ", i + 1), theme::key_hint_style().bg(bg)),
                    Span::styled(
                        format!("{kind_lbl}: "),
                        Style::default().fg(theme::MOCHA_MAUVE).bg(bg),
                    ),
                    Span::styled(p.preview.clone(), theme::text_style().bg(bg)),
                ])
                .style(Style::default().bg(bg)),
            );
        }
        Paragraph::new(lines).render(
            Rect::new(
                inner.x + 1,
                inner.y,
                inner.width.saturating_sub(2),
                inner.height.saturating_sub(1),
            ),
            buf,
        );
        Paragraph::new(Line::from(Span::styled(
            "1-9 / ↵: Edit · j/k: Move · Esc: Cancel",
            theme::dim_style(),
        )))
        .render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width.saturating_sub(2),
                1,
            ),
            buf,
        );
    }
}

// ---------------------------------------------------------------------------
// Generic Confirmation Modal (`D` Resolve/Reopen, `X` Delete Comment/Reply)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingConfirmAction {
    ResolveToggle {
        file_id: String,
        comment: DriveComment,
    },
    DeleteComment {
        file_id: String,
        comment_id: String,
    },
    DeleteReply {
        file_id: String,
        comment_id: String,
        reply_id: String,
    },
    DiscardEditSession,
    DiscardFailedBatch,
    DeleteSheetTab {
        sheet_id: i64,
        title: String,
    },
    DiscardSheetEditSession,
    DiscardSheetFailedBatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmModalOutcome {
    None,
    Cancel,
    Confirm(Box<PendingConfirmAction>),
}

#[derive(Debug, Clone, Default)]
pub struct ConfirmActionModal {
    pub open: bool,
    pub title: String,
    pub message: String,
    pub danger: bool,
    pub action: Option<PendingConfirmAction>,
    /// 0 = Confirm, 1 = Cancel
    pub selected: usize,
}

impl ConfirmActionModal {
    pub fn open_for(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        danger: bool,
        action: PendingConfirmAction,
    ) {
        self.open = true;
        self.title = title.into();
        self.message = message.into();
        self.danger = danger;
        self.action = Some(action);
        self.selected = 0;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ConfirmModalOutcome {
        if !self.open {
            return ConfirmModalOutcome::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                self.open = false;
                self.action = None;
                ConfirmModalOutcome::Cancel
            }
            KeyCode::Char('y') => {
                self.open = false;
                match self.action.take() {
                    Some(a) => ConfirmModalOutcome::Confirm(Box::new(a)),
                    None => ConfirmModalOutcome::Cancel,
                }
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('h')
            | KeyCode::Char('l')
            | KeyCode::Tab
            | KeyCode::BackTab => {
                self.selected = 1 - self.selected;
                ConfirmModalOutcome::None
            }
            KeyCode::Enter => {
                self.open = false;
                if self.selected == 0 {
                    match self.action.take() {
                        Some(a) => ConfirmModalOutcome::Confirm(Box::new(a)),
                        None => ConfirmModalOutcome::Cancel,
                    }
                } else {
                    self.action = None;
                    ConfirmModalOutcome::Cancel
                }
            }
            _ => ConfirmModalOutcome::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.open {
            return;
        }
        let rect = centered_fixed_rect(54, 7, area);
        Clear.render(rect, buf);
        let border_st = if self.danger {
            theme::error_style()
        } else {
            theme::focused_border_style()
        };
        let title_col = if self.danger {
            theme::MOCHA_RED
        } else {
            theme::MOCHA_BLUE
        };
        let block = Block::default()
            .title(Span::styled(
                format!(" {} ", self.title),
                Style::default().fg(title_col).add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(border_st)
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        let btn = |label: &str, idx: usize, accent: Color| -> Span<'static> {
            let st = if self.selected == idx {
                Style::default()
                    .bg(accent)
                    .fg(theme::MOCHA_CRUST)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::subtext_style()
            };
            Span::styled(format!(" {label} "), st)
        };
        let confirm_col = if self.danger {
            theme::MOCHA_RED
        } else {
            theme::MOCHA_BLUE
        };

        let lines = vec![
            Line::from(Span::styled(self.message.clone(), theme::text_style())),
            Line::from(""),
            Line::from(vec![
                btn("[y] Confirm", 0, confirm_col),
                Span::raw("   "),
                btn("[n/Esc] Cancel", 1, theme::MOCHA_BLUE),
            ]),
        ];
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .render(inner, buf);
    }
}

// ---------------------------------------------------------------------------
// Comment / Reply / Edit Composer Modal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentModalKind {
    NewComment {
        quoted: Option<String>,
    },
    Reply {
        comment_id: String,
        author: String,
    },
    EditComment {
        comment_id: String,
    },
    EditReply {
        comment_id: String,
        reply_id: String,
    },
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

    pub fn open_edit_reply(&mut self, comment_id: String, reply_id: String, existing: &str) {
        self.open = true;
        self.kind = CommentModalKind::EditReply {
            comment_id,
            reply_id,
        };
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

    /// Whether this composer kind docks inline inside the Comments sidebar on wide terminals
    /// (`NewComment` and `Reply` dock inline; `EditComment` and `EditReply` stay in the modal).
    pub fn supports_inline(&self) -> bool {
        matches!(
            self.kind,
            CommentModalKind::NewComment { .. } | CommentModalKind::Reply { .. }
        )
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> CommentModalAction {
        if !self.open {
            return CommentModalAction::None;
        }
        if dash_ui::terminal::is_submit_key(key)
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
            CommentModalKind::NewComment { quoted: Some(_) } => " New Quoted Comment ".to_string(),
            CommentModalKind::NewComment { quoted: None } => " New Doc-Level Comment ".to_string(),
            CommentModalKind::Reply { author, .. } => format!(" Reply to {author} "),
            CommentModalKind::EditComment { .. } => " Edit Comment ".to_string(),
            CommentModalKind::EditReply { .. } => " Edit Reply ".to_string(),
        };
        let block = Block::default()
            .title(Span::styled(
                title,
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
            let preview_lines = wrap_comment_text(
                &format!("Quote: “{q}”"),
                inner.width.saturating_sub(4) as usize,
            );
            if let Some(first) = preview_lines.first() {
                Paragraph::new(Line::from(Span::styled(
                    first.clone(),
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::ITALIC),
                )))
                .render(Rect::new(inner.x + 1, y, inner.width - 2, 1), buf);
                y += 2;
            }
        }

        let input_h = inner.y + inner.height.saturating_sub(2) - y;
        let input_rect = Rect::new(inner.x + 1, y, inner.width - 2, input_h.max(1));
        let cursor = self.input.render(input_rect, buf, true);

        let hint = Line::from(Span::styled(
            "C-↵ / Normal+↵: Post · ↵: Newline · Esc (Normal): Cancel",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    #[test]
    fn wrap_comment_text_never_truncates_long_paragraphs() {
        let long = "This is a long comment body with multiple words that should cleanly wrap across several lines without losing a single character.";
        let wrapped = wrap_comment_text(long, 24);
        assert!(wrapped.len() >= 5);
        assert_eq!(wrapped.join(" "), long);
    }

    #[test]
    fn comment_composer_submits_on_ctrl_enter_and_not_ctrl_s() {
        let mut comp = CommentComposerModal::default();
        comp.open_new(None);
        comp.input.insert_str("Looks good!");

        // Ctrl+s must NOT submit
        assert_eq!(
            comp.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            CommentModalAction::None
        );
        assert!(comp.open);

        // C-↵ submits cleanly
        assert_eq!(
            comp.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            CommentModalAction::Submit {
                kind: CommentModalKind::NewComment { quoted: None },
                content: "Looks good!".to_string(),
            }
        );
        assert!(!comp.open);
    }

    #[test]
    fn inline_comment_composer_docks_new_and_reply_with_rail_and_cursor() {
        let c = DriveComment {
            id: "c1".to_string(),
            content: "Please check this paragraph.".to_string(),
            author: crate::model::CommentAuthor {
                display_name: "Alice".to_string(),
                email_address: "alice@example.com".to_string(),
                me: false,
            },
            created_time: None,
            modified_time: None,
            resolved: false,
            deleted: false,
            quoted_file_content: None,
            anchor: None,
            replies: vec![],
        };
        let items = vec![DisplayComment {
            comment: c,
            thread_number: 1,
            anchor_order: Some(0),
            anchor_label: Some("L1".to_string()),
            anchor_tab_idx: None,
            is_for_you: false,
        }];

        // Reply attaches directly below parent card with `┠─ ` rail and returns cursor
        let mut comp = CommentComposerModal::default();
        comp.open_reply("c1".to_string(), "Alice".to_string());
        assert!(comp.supports_inline());
        comp.input.insert_str("Done!");
        let mut sidebar = CommentsSidebarState::default();
        let area = Rect::new(0, 0, 36, 18);
        let mut buf = Buffer::empty(area);
        let cur = render_doc_comments_sidebar(
            area,
            &mut buf,
            true,
            &items,
            0,
            CommentFilterConfig::default(),
            &mut sidebar,
            Utc::now(),
            Some(&mut comp),
            None,
        );
        assert!(
            cur.is_some(),
            "expected hardware cursor inside inline reply"
        );
        let rendered: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("┠─ Reply to Alice"));
        assert!(rendered.contains("Done!"));
        assert!(rendered.contains("C-↵ Post · Esc×2"));

        // EditComment stays centered modal (not inline)
        comp.open_edit("c1".to_string(), "Edited");
        assert!(!comp.supports_inline());
    }

    #[test]
    fn pending_scroll_to_ai_scrolls_to_second_and_third_tall_ai_threads() {
        use crate::ai::AiTurn;

        let make_tall_thread = |id: &str, question: &str| AiThread {
            id: id.to_string(),
            conversation_id: Some(format!("cid-{id}")),
            doc_id: "doc-1".to_string(),
            anchor_quote: None,
            model: Some("gemini-4-carbon-low".to_string()),
            turns: vec![AiTurn {
                question: question.to_string(),
                answer: (1..=12)
                    .map(|i| format!("Paragraph line {i} for {id} with plenty of detail."))
                    .collect::<Vec<_>>()
                    .join("\n"),
                timestamp: Utc::now(),
            }],
            pending_question: None,
            streaming_buffer: String::new(),
            running: false,
            error: None,
            updated_at: Utc::now(),
        };

        let threads = vec![
            make_tall_thread("ai-1", "First tall AI question"),
            make_tall_thread("ai-2", "Second target AI question"),
            make_tall_thread("ai-3", "Third target AI question"),
        ];

        let mut sidebar = CommentsSidebarState::default();
        let area = Rect::new(0, 0, 42, 10);

        // Scroll to 2nd AI thread when 1st thread exceeds the 9-row viewport
        sidebar.pending_scroll_to_ai = true;
        let mut buf2 = Buffer::empty(area);
        render_doc_comments_sidebar(
            area,
            &mut buf2,
            true,
            &[],
            0,
            CommentFilterConfig::default(),
            &mut sidebar,
            Utc::now(),
            None,
            Some(AiSidebarContext {
                threads: &threads,
                focused_thread_id: Some("ai-2"),
                inline_composer: None,
                spinner_tick: 0,
            }),
        );
        assert!(!sidebar.pending_scroll_to_ai);
        let scroll_2 = sidebar.scroll;
        assert!(
            scroll_2 > 10,
            "expected scroll past tall 1st thread, got {scroll_2}"
        );
        let rendered_2: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf2[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_2.contains("Second target AI question"));

        // Scroll further down to 3rd AI thread
        sidebar.pending_scroll_to_ai = true;
        let mut buf3 = Buffer::empty(area);
        render_doc_comments_sidebar(
            area,
            &mut buf3,
            true,
            &[],
            0,
            CommentFilterConfig::default(),
            &mut sidebar,
            Utc::now(),
            None,
            Some(AiSidebarContext {
                threads: &threads,
                focused_thread_id: Some("ai-3"),
                inline_composer: None,
                spinner_tick: 0,
            }),
        );
        assert!(!sidebar.pending_scroll_to_ai);
        assert!(
            sidebar.scroll > scroll_2,
            "expected scroll to advance past 2nd thread ({scroll_2}), got {}",
            sidebar.scroll
        );
        let rendered_3: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf3[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_3.contains("Third target AI question"));
    }
}
