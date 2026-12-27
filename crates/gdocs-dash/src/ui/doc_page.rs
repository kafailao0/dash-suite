//! Google Docs Reader & Comments (`DocPage`) view state, Vim Normal/Visual navigation,
//! Tabs & Outline modal (`o`), folding (`t`), sticky breadcrumb, and bidirectional comment sync.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::docs::ast::{OutlineEntry, ParsedDocument};
use crate::docs::editor::DocEditorState;
use crate::docs::render::{anchor_comments_to_lines, render_doc_tab, RenderedDoc};
use crate::model::{CommentFilter, CommentSort, DriveComment, DriveFile, DriveUser};
use crate::ui::comments::{filter_and_sort_comments, render_comments_sidebar, DisplayComment};

/// Pane focus / layout cycle for `DocPage` (`Tab` / `Shift+Tab`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocPaneMode {
    DocSplit,
    CommentsSplit,
    DocFullWidth,
}

impl DocPaneMode {
    pub fn next(self) -> Self {
        match self {
            Self::DocSplit => Self::CommentsSplit,
            Self::CommentsSplit => Self::DocFullWidth,
            Self::DocFullWidth => Self::DocSplit,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::DocSplit => Self::DocFullWidth,
            Self::CommentsSplit => Self::DocSplit,
            Self::DocFullWidth => Self::CommentsSplit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocVisualMode {
    None,
    Char {
        anchor_line: usize,
        anchor_col: usize,
    },
    Line {
        anchor_line: usize,
    },
}

/// Tabs & Outline modal (`o`) state.
#[derive(Debug, Clone, Default)]
pub struct OutlineModal {
    pub open: bool,
    pub cursor: usize,
    pub entries: Vec<OutlineModalItem>,
}

#[derive(Debug, Clone)]
pub enum OutlineModalItem {
    Tab {
        tab_idx: usize,
        title: String,
        nesting: usize,
    },
    Heading {
        block_idx: usize,
        level: u8,
        title: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlineModalAction {
    None,
    Close,
    SelectTab(usize),
    JumpHeading(usize),
}

impl OutlineModal {
    pub fn open_for(&mut self, doc: &ParsedDocument, active_tab: usize) {
        self.open = true;
        self.cursor = 0;
        self.entries.clear();
        if doc.tabs.len() > 1 {
            for (i, t) in doc.tabs.iter().enumerate() {
                self.entries.push(OutlineModalItem::Tab {
                    tab_idx: i,
                    title: t.title.clone(),
                    nesting: t.nesting_level,
                });
            }
        }
        if let Some(tab) = doc.tabs.get(active_tab) {
            for OutlineEntry {
                block_idx,
                level,
                title,
                ..
            } in &tab.outline
            {
                self.entries.push(OutlineModalItem::Heading {
                    block_idx: *block_idx,
                    level: *level,
                    title: title.clone(),
                });
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> OutlineModalAction {
        if !self.open {
            return OutlineModalAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('o') => {
                self.open = false;
                OutlineModalAction::Close
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.entries.is_empty() {
                    self.cursor = (self.cursor + 1) % self.entries.len();
                }
                OutlineModalAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if !self.entries.is_empty() {
                    self.cursor = (self.cursor + self.entries.len() - 1) % self.entries.len();
                }
                OutlineModalAction::None
            }
            KeyCode::Enter => {
                self.open = false;
                match self.entries.get(self.cursor) {
                    Some(OutlineModalItem::Tab { tab_idx, .. }) => {
                        OutlineModalAction::SelectTab(*tab_idx)
                    }
                    Some(OutlineModalItem::Heading { block_idx, .. }) => {
                        OutlineModalAction::JumpHeading(*block_idx)
                    }
                    None => OutlineModalAction::Close,
                }
            }
            _ => OutlineModalAction::None,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, active_tab: usize) {
        if !self.open {
            return;
        }
        let h = (self.entries.len() as u16 + 5).clamp(8, area.height.saturating_sub(4));
        let rect = centered_fixed_rect(64, h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(" Tabs & Document Outline ")
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if self.entries.is_empty() {
            Paragraph::new(Line::from(Span::styled(
                "No headings or tabs found in this document.",
                theme::dim_style(),
            )))
            .render(Rect::new(inner.x + 1, inner.y + 1, inner.width - 2, 1), buf);
            return;
        }

        let mut lines = Vec::new();
        for (idx, item) in self.entries.iter().enumerate() {
            let sel = idx == self.cursor;
            let bg = if sel {
                theme::TINT_SELECTION_BG
            } else {
                Color::Reset
            };
            match item {
                OutlineModalItem::Tab {
                    tab_idx,
                    title,
                    nesting,
                } => {
                    let indent = "  ".repeat(*nesting);
                    let active_mark = if *tab_idx == active_tab {
                        "● "
                    } else {
                        "○ "
                    };
                    lines.push(Line::from(vec![
                        Span::styled(if sel { "▸ " } else { "  " }, theme::accent_style().bg(bg)),
                        Span::styled(
                            format!("{indent}TAB {active_mark}{title}"),
                            Style::default()
                                .fg(theme::MOCHA_MAUVE)
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }
                OutlineModalItem::Heading { level, title, .. } => {
                    let indent = "  ".repeat(level.saturating_sub(1) as usize);
                    let hashes = "#".repeat(*level as usize);
                    lines.push(Line::from(vec![
                        Span::styled(if sel { "▸ " } else { "  " }, theme::accent_style().bg(bg)),
                        Span::styled(
                            format!("{indent}{hashes} "),
                            Style::default().fg(theme::MOCHA_BLUE).bg(bg),
                        ),
                        Span::styled(title.clone(), theme::text_style().bg(bg)),
                    ]));
                }
            }
        }
        let scroll_y = self
            .cursor
            .saturating_sub(inner.height.saturating_sub(4) as usize) as u16;
        Paragraph::new(lines).scroll((scroll_y, 0)).render(
            Rect::new(
                inner.x,
                inner.y,
                inner.width,
                inner.height.saturating_sub(1),
            ),
            buf,
        );
        Paragraph::new(Line::from(Span::styled(
            "Enter: Jump · j/k: Navigate · Esc/o: Close",
            theme::dim_style(),
        )))
        .render(
            Rect::new(
                inner.x + 1,
                inner.y + inner.height.saturating_sub(1),
                inner.width - 2,
                1,
            ),
            buf,
        );
    }
}

/// Complete live state for an opened Google Doc (`DocPage`).
#[derive(Debug, Clone)]
pub struct DocPageState {
    pub file: DriveFile,
    pub doc: ParsedDocument,
    pub active_tab: usize,
    pub pane_mode: DocPaneMode,
    pub user_overrode_pane: bool,

    // Navigation & visual selection
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub scroll: usize,
    pub visual: DocVisualMode,
    pub folded_headings: HashSet<usize>,
    pub show_suggestions: bool,

    // In-doc search
    pub search_query: Option<String>,
    pub search_matches: Vec<usize>,
    pub search_match_idx: usize,

    // Comments state
    pub comments: Vec<DriveComment>,
    pub comment_filter: CommentFilter,
    pub comment_sort: CommentSort,
    pub comment_cursor: usize,
    pub comment_anchors: HashMap<String, usize>,
    pub displayed_comments: Vec<DisplayComment>,

    // Cached render
    pub last_render_width: usize,
    pub rendered: RenderedDoc,
    pub outline_modal: OutlineModal,
    /// Active in-TUI WYSIWYG Vim Editor (`Some` when Edit Mode is toggled on via `M` or `i`).
    pub editor: Option<DocEditorState>,
}

impl DocPageState {
    pub fn new(
        file: DriveFile,
        doc: ParsedDocument,
        comments: Vec<DriveComment>,
        show_suggestions: bool,
        initial_line: usize,
    ) -> Self {
        let has_open_comments = comments.iter().any(|c| !c.deleted && !c.resolved);
        let pane_mode = if has_open_comments {
            DocPaneMode::DocSplit
        } else {
            DocPaneMode::DocFullWidth
        };
        let mut links = HyperlinkRegistry::new();
        let rendered = if let Some(tab) = doc.tabs.first() {
            render_doc_tab(tab, 80, &HashSet::new(), show_suggestions, &mut links)
        } else {
            RenderedDoc {
                lines: Vec::new(),
                block_to_line: HashMap::new(),
                image_slots: HashMap::new(),
            }
        };
        let clamped_line = initial_line.min(rendered.lines.len().saturating_sub(1));
        let mut st = Self {
            file,
            doc,
            active_tab: 0,
            pane_mode,
            user_overrode_pane: false,
            cursor_line: clamped_line,
            cursor_col: 0,
            scroll: clamped_line.saturating_sub(4),
            visual: DocVisualMode::None,
            folded_headings: HashSet::new(),
            show_suggestions,
            search_query: None,
            search_matches: Vec::new(),
            search_match_idx: 0,
            comments,
            comment_filter: CommentFilter::Open,
            comment_sort: CommentSort::DocumentOrder,
            comment_cursor: 0,
            comment_anchors: HashMap::new(),
            displayed_comments: Vec::new(),
            last_render_width: 80,
            rendered,
            outline_modal: OutlineModal::default(),
            editor: None,
        };
        st.recompute_comment_views(None);
        st
    }

    pub fn set_comments(&mut self, comments: Vec<DriveComment>, me: Option<&DriveUser>) {
        let has_open = comments.iter().any(|c| !c.deleted && !c.resolved);
        self.comments = comments;
        if !self.user_overrode_pane {
            self.pane_mode = if has_open {
                DocPaneMode::DocSplit
            } else {
                DocPaneMode::DocFullWidth
            };
        }
        self.recompute_comment_views(me);
    }

    pub fn re_render(
        &mut self,
        width: usize,
        me: Option<&DriveUser>,
        hyperlinks: &mut HyperlinkRegistry,
    ) {
        self.last_render_width = width;
        if let Some(tab) = self.doc.tabs.get(self.active_tab) {
            self.rendered = render_doc_tab(
                tab,
                width,
                &self.folded_headings,
                self.show_suggestions,
                hyperlinks,
            );
        }
        if !self.rendered.lines.is_empty() {
            self.cursor_line = self.cursor_line.min(self.rendered.lines.len() - 1);
        } else {
            self.cursor_line = 0;
        }
        self.recompute_comment_views(me);
        if let Some(q) = self.search_query.clone() {
            self.recompute_search_matches(&q);
        }
    }

    pub fn recompute_comment_views(&mut self, me: Option<&DriveUser>) {
        self.comment_anchors = anchor_comments_to_lines(&self.comments, &self.rendered);
        let mut labels = HashMap::new();
        for (cid, &line_idx) in &self.comment_anchors {
            labels.insert(cid.clone(), format!("L{}", line_idx + 1));
        }
        self.displayed_comments = filter_and_sort_comments(
            &self.comments,
            &self.comment_anchors,
            &labels,
            self.comment_filter,
            self.comment_sort,
            me,
        );
        if !self.displayed_comments.is_empty() {
            self.comment_cursor = self.comment_cursor.min(self.displayed_comments.len() - 1);
        } else {
            self.comment_cursor = 0;
        }
    }

    /// Sync the comments sidebar cursor to the comment anchored nearest `self.cursor_line`.
    pub fn sync_comment_to_cursor(&mut self) {
        let mut best: Option<(usize, usize)> = None;
        for (idx, dc) in self.displayed_comments.iter().enumerate() {
            if let Some(anchor_line) = dc.anchor_order {
                let dist = anchor_line.abs_diff(self.cursor_line);
                if best.map(|(_, d)| dist < d).unwrap_or(true) {
                    best = Some((idx, dist));
                }
            }
        }
        if let Some((idx, dist)) = best {
            if dist <= 12 {
                self.comment_cursor = idx;
            }
        }
    }

    /// Sync the document cursor to the currently selected comment's anchor line.
    pub fn sync_cursor_to_comment(&mut self) {
        if let Some(dc) = self.displayed_comments.get(self.comment_cursor) {
            if let Some(line_idx) = dc.anchor_order {
                if line_idx < self.rendered.lines.len() {
                    self.cursor_line = line_idx;
                }
            }
        }
    }

    pub fn switch_tab(&mut self, tab_idx: usize, me: Option<&DriveUser>) {
        if tab_idx < self.doc.tabs.len() {
            self.active_tab = tab_idx;
            self.cursor_line = 0;
            self.cursor_col = 0;
            self.scroll = 0;
            self.visual = DocVisualMode::None;
            self.folded_headings.clear();
            let mut dummy = HyperlinkRegistry::new();
            self.re_render(self.last_render_width, me, &mut dummy);
        }
    }

    pub fn toggle_fold_at_cursor(&mut self, me: Option<&DriveUser>) -> bool {
        let Some(rl) = self.rendered.lines.get(self.cursor_line) else {
            return false;
        };
        if !rl.is_heading {
            return false;
        }
        let b_idx = rl.block_idx;
        if !self.folded_headings.remove(&b_idx) {
            self.folded_headings.insert(b_idx);
        }
        let mut dummy = HyperlinkRegistry::new();
        self.re_render(self.last_render_width, me, &mut dummy);
        true
    }

    pub fn jump_to_block(&mut self, block_idx: usize) {
        if let Some(&line_idx) = self.rendered.block_to_line.get(&block_idx) {
            self.cursor_line = line_idx.min(self.rendered.lines.len().saturating_sub(1));
        }
    }

    /// Extract currently selected Visual text, or the active line's plain text for quoting/yanking.
    pub fn selected_or_line_text(&self) -> String {
        match self.visual {
            DocVisualMode::Line { anchor_line } => {
                let (lo, hi) = if anchor_line <= self.cursor_line {
                    (anchor_line, self.cursor_line)
                } else {
                    (self.cursor_line, anchor_line)
                };
                self.rendered.lines[lo..=hi.min(self.rendered.lines.len().saturating_sub(1))]
                    .iter()
                    .map(|l| l.plain_text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .trim()
                    .to_string()
            }
            DocVisualMode::Char {
                anchor_line,
                anchor_col,
            } => {
                let ((l1, c1), (l2, c2)) =
                    if (anchor_line, anchor_col) <= (self.cursor_line, self.cursor_col) {
                        (
                            (anchor_line, anchor_col),
                            (self.cursor_line, self.cursor_col),
                        )
                    } else {
                        (
                            (self.cursor_line, self.cursor_col),
                            (anchor_line, anchor_col),
                        )
                    };
                let mut out = Vec::new();
                let max_li = l2.min(self.rendered.lines.len().saturating_sub(1));
                for (li, rl) in self
                    .rendered
                    .lines
                    .iter()
                    .enumerate()
                    .take(max_li + 1)
                    .skip(l1)
                {
                    let chars: Vec<char> = rl.plain_text.chars().collect();
                    let start = if li == l1 { c1.min(chars.len()) } else { 0 };
                    let end = if li == l2 {
                        (c2 + 1).min(chars.len())
                    } else {
                        chars.len()
                    };
                    if start <= end {
                        out.push(chars[start..end].iter().collect::<String>());
                    }
                }
                out.join("\n").trim().to_string()
            }
            DocVisualMode::None => self
                .rendered
                .lines
                .get(self.cursor_line)
                .map(|l| l.plain_text.trim().to_string())
                .unwrap_or_default(),
        }
    }

    /// Word under the cursor for `*` / `#` Vim search.
    pub fn word_under_cursor(&self) -> Option<String> {
        let line = &self.rendered.lines.get(self.cursor_line)?.plain_text;
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            return None;
        }
        let mut idx = self.cursor_col.min(chars.len() - 1);
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        if !is_word(chars[idx]) {
            idx = chars[idx..]
                .iter()
                .position(|&c| is_word(c))
                .map(|p| p + idx)?;
        }
        let mut start = idx;
        while start > 0 && is_word(chars[start - 1]) {
            start -= 1;
        }
        let mut end = idx + 1;
        while end < chars.len() && is_word(chars[end]) {
            end += 1;
        }
        Some(chars[start..end].iter().collect())
    }

    pub fn run_search(&mut self, query: &str, forward: bool) -> usize {
        let q = query.trim().to_string();
        if q.is_empty() {
            self.search_query = None;
            self.search_matches.clear();
            return 0;
        }
        self.search_query = Some(q.clone());
        self.recompute_search_matches(&q);
        if !self.search_matches.is_empty() {
            if forward {
                self.search_match_idx = self
                    .search_matches
                    .iter()
                    .position(|&l| l >= self.cursor_line)
                    .unwrap_or(0);
            } else {
                self.search_match_idx = self
                    .search_matches
                    .iter()
                    .rposition(|&l| l <= self.cursor_line)
                    .unwrap_or(self.search_matches.len() - 1);
            }
            self.cursor_line = self.search_matches[self.search_match_idx];
        }
        self.search_matches.len()
    }

    fn recompute_search_matches(&mut self, query: &str) {
        let needle = query.to_ascii_lowercase();
        self.search_matches = self
            .rendered
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.plain_text.to_ascii_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
    }

    pub fn next_search_match(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        if forward {
            self.search_match_idx = (self.search_match_idx + 1) % self.search_matches.len();
        } else {
            self.search_match_idx =
                (self.search_match_idx + self.search_matches.len() - 1) % self.search_matches.len();
        }
        self.cursor_line = self.search_matches[self.search_match_idx];
    }

    pub fn selected_comment(&self) -> Option<&DriveComment> {
        self.displayed_comments
            .get(self.comment_cursor)
            .map(|d| &d.comment)
    }

    pub fn all_links(&self) -> Vec<dash_ui::modals::LinkItem> {
        let mut links = Vec::new();
        if let Some(tab) = self.doc.tabs.get(self.active_tab) {
            links.extend(tab.links.clone());
        }
        links
    }

    pub fn full_plain_text(&self) -> String {
        self.rendered
            .lines
            .iter()
            .map(|l| l.plain_text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Render the full `DocPage` (top bar + sticky breadcrumb + body + collapsible comments sidebar).
/// Returns visible inline image slots `(object_id, inner_canvas_rect)` for optional Kitty graphics placement.
pub fn render_doc_page(
    area: Rect,
    buf: &mut Buffer,
    state: &mut DocPageState,
    me: Option<&DriveUser>,
    now: DateTime<Utc>,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<(String, Rect)> {
    let mut visible_images = Vec::new();
    if area.height < 5 || area.width < 24 {
        return visible_images;
    }

    let has_multi_tabs = state.doc.tabs.len() > 1;
    let top_h = if has_multi_tabs { 3 } else { 2 };
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(1)])
        .split(area);

    let show_sidebar = state.pane_mode != DocPaneMode::DocFullWidth && area.width >= 76;
    let (body_area, sidebar_area) = if show_sidebar {
        let h_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(68), Constraint::Percentage(32)])
            .split(v_chunks[1]);
        (h_chunks[0], Some(h_chunks[1]))
    } else {
        (v_chunks[1], None)
    };

    // Re-wrap doc lines if body width changed (minus borders & 2-col gutter)
    let body_text_w = body_area.width.saturating_sub(5) as usize;
    if body_text_w >= 20 && body_text_w != state.last_render_width {
        state.re_render(body_text_w, me, hyperlinks);
    } else {
        // Still register links for OSC 8 overlay every frame
        if let Some(tab) = state.doc.tabs.get(state.active_tab) {
            state.rendered = render_doc_tab(
                tab,
                body_text_w.max(20),
                &state.folded_headings,
                state.show_suggestions,
                hyperlinks,
            );
        }
    }

    // Keep scroll viewport aligned with cursor_line
    let view_h = body_area.height.saturating_sub(2) as usize;
    if view_h > 0 {
        if state.cursor_line < state.scroll {
            state.scroll = state.cursor_line;
        } else if state.cursor_line >= state.scroll + view_h {
            state.scroll = state.cursor_line + 1 - view_h;
        }
    }

    render_doc_header(v_chunks[0], buf, state);
    render_doc_body(body_area, buf, state);

    // Collect visible inline image canvas rectangles inside the body viewport
    if !state.outline_modal.open && view_h > 2 {
        let inner_x = body_area.x + 4;
        let inner_y = body_area.y + 1;
        let max_img_w = body_area.width.saturating_sub(8).min(50);
        for (obj_id, &(start_line, slot_h)) in &state.rendered.image_slots {
            // Leave top border + title row (lines 0..2) and bottom border (last line) intact
            let img_top_line = start_line + 2;
            let img_rows = slot_h.saturating_sub(3);
            if img_rows >= 2
                && img_top_line >= state.scroll
                && img_top_line + img_rows <= state.scroll + view_h
            {
                let screen_y = inner_y + (img_top_line - state.scroll) as u16;
                visible_images.push((
                    obj_id.clone(),
                    Rect::new(inner_x, screen_y, max_img_w, img_rows as u16),
                ));
            }
        }
    }

    if let Some(sb_rect) = sidebar_area {
        render_comments_sidebar(
            sb_rect,
            buf,
            state.pane_mode == DocPaneMode::CommentsSplit,
            &state.displayed_comments,
            state.comment_cursor,
            state.comment_filter,
            state.comment_sort,
            Some(state.show_suggestions),
            None,
            now,
        );
    }

    if state.outline_modal.open {
        state.outline_modal.render(area, buf, state.active_tab);
    }

    visible_images
}

fn render_doc_header(area: Rect, buf: &mut Buffer, state: &DocPageState) {
    let total_lines = state.rendered.lines.len().max(1);
    let pct = ((state.cursor_line + 1) * 100 / total_lines).min(100);
    let crumb = state
        .rendered
        .lines
        .get(state.cursor_line)
        .map(|l| l.heading_crumb.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Top");

    let mode_pill = match state.visual {
        DocVisualMode::None => (" NORMAL ", theme::MOCHA_BLUE),
        DocVisualMode::Char { .. } => (" VISUAL ", theme::MOCHA_MAUVE),
        DocVisualMode::Line { .. } => (" V-LINE ", theme::MOCHA_MAUVE),
    };

    let open_comments = state
        .comments
        .iter()
        .filter(|c| !c.deleted && !c.resolved)
        .count();

    let bar_w = 10usize;
    let filled = (pct * bar_w) / 100;
    let progress = format!(
        "[{}{}] {:>3}%",
        "█".repeat(filled),
        "░".repeat(bar_w - filled),
        pct
    );

    let title_line = Line::from(vec![
        Span::styled(
            mode_pill.0,
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(mode_pill.1)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            state.file.name.clone(),
            theme::text_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  󰆈 {open_comments} "),
            Style::default().fg(theme::MOCHA_MAUVE),
        ),
        if let Some(q) = &state.search_query {
            Span::styled(
                format!(
                    " /\"{q}\" ({}/{}) ",
                    if state.search_matches.is_empty() {
                        0
                    } else {
                        state.search_match_idx + 1
                    },
                    state.search_matches.len()
                ),
                Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(theme::MOCHA_YELLOW),
            )
        } else {
            Span::raw("")
        },
    ]);
    Paragraph::new(title_line).render(Rect::new(area.x, area.y, area.width, 1), buf);

    let mut y = area.y + 1;
    if state.doc.tabs.len() > 1 && y < area.y + area.height {
        let mut tab_spans = vec![Span::styled(" Tabs: ", theme::dim_style())];
        for (i, tab) in state.doc.tabs.iter().enumerate() {
            let active = i == state.active_tab;
            let st = if active {
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(theme::TINT_ACTIVE_TAB_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::dim_style()
            };
            tab_spans.push(Span::styled(format!(" {} ", tab.title), st));
            tab_spans.push(Span::raw(" "));
        }
        Paragraph::new(Line::from(tab_spans)).render(Rect::new(area.x, y, area.width, 1), buf);
        y += 1;
    }

    // Sticky section breadcrumb + scroll progress bar
    if y < area.y + area.height {
        let prog_w = progress.len() as u16 + 2;
        let crumb_line = Line::from(vec![
            Span::styled(" § ", Style::default().fg(theme::MOCHA_LAVENDER)),
            Span::styled(crumb.to_string(), theme::subtext_style()),
        ]);
        Paragraph::new(crumb_line).render(
            Rect::new(area.x, y, area.width.saturating_sub(prog_w), 1),
            buf,
        );
        if area.width > prog_w {
            Paragraph::new(Line::from(Span::styled(
                format!("{progress} "),
                Style::default().fg(theme::MOCHA_SAPPHIRE),
            )))
            .render(Rect::new(area.x + area.width - prog_w, y, prog_w, 1), buf);
        }
    }
}

fn render_doc_body(area: Rect, buf: &mut Buffer, state: &DocPageState) {
    let focused = state.pane_mode != DocPaneMode::CommentsSplit;
    let border_style = if focused {
        theme::focused_border_style()
    } else {
        theme::border_style()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(Color::Reset));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.height == 0 || inner.width < 4 {
        return;
    }

    let anchored_lines: HashSet<usize> = state.comment_anchors.values().copied().collect();
    let search_set: HashSet<usize> = state.search_matches.iter().copied().collect();

    let view_h = inner.height as usize;
    let start = state
        .scroll
        .min(state.rendered.lines.len().saturating_sub(1));
    let end = (start + view_h).min(state.rendered.lines.len());

    let visual_range = match state.visual {
        DocVisualMode::Line { anchor_line } => {
            let lo = anchor_line.min(state.cursor_line);
            let hi = anchor_line.max(state.cursor_line);
            Some((lo, hi))
        }
        DocVisualMode::Char { anchor_line, .. } => {
            let lo = anchor_line.min(state.cursor_line);
            let hi = anchor_line.max(state.cursor_line);
            Some((lo, hi))
        }
        DocVisualMode::None => None,
    };

    for (row_offset, line_idx) in (start..end).enumerate() {
        let y = inner.y + row_offset as u16;
        let rl = &state.rendered.lines[line_idx];
        let is_cursor = line_idx == state.cursor_line;
        let in_visual = visual_range
            .map(|(lo, hi)| line_idx >= lo && line_idx <= hi)
            .unwrap_or(false);
        let has_anchor = anchored_lines.contains(&line_idx);
        let is_match = search_set.contains(&line_idx);

        // 2-column gutter: cursor / comment anchor marker
        let gutter_char = if is_cursor {
            "▎ "
        } else if has_anchor {
            "💬"
        } else {
            "  "
        };
        let gutter_style = if is_cursor {
            Style::default().fg(theme::MOCHA_BLUE)
        } else if has_anchor {
            Style::default().fg(theme::MOCHA_PEACH)
        } else {
            theme::dim_style()
        };

        let row_bg = if in_visual {
            theme::TINT_SELECTION_BG
        } else if is_cursor && focused {
            theme::TINT_UNREAD_BG
        } else if is_match {
            theme::TINT_HIGHLIGHT_BG
        } else {
            Color::Reset
        };

        let mut spans = vec![Span::styled(gutter_char, gutter_style.bg(row_bg))];
        for sp in &rl.line.spans {
            let mut st = sp.style;
            if row_bg != Color::Reset && st.bg.is_none() {
                st = st.bg(row_bg);
            }
            spans.push(Span::styled(sp.content.clone(), st));
        }

        Paragraph::new(Line::from(spans))
            .style(Style::default().bg(row_bg))
            .render(Rect::new(inner.x, y, inner.width, 1), buf);
    }
}
