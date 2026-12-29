//! Google Docs Reader & Comments (`DocPage`) view state, always-on Vim Normal/Visual
//! character block cursor + chrome masking, full Vim motions, live `/` search highlighting,
//! frameless layout, 2-line header, sticky breadcrumb + knob progress bar, upgraded Tabs &
//! Outline modal (`o`), Kitty Unicode inline image placeholders, and bidirectional comment sync.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::modals::{centered_fixed_rect, highlight_search_spans, LinkItem};
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::docs::ast::{DocBlock, OutlineEntry, ParsedDocument};
use crate::docs::editor::{DocEditorMode, DocEditorState, DocFlushState};
use crate::docs::render::{
    anchor_comments_to_lines, locate_editor_cursor, render_doc_tab_with_options, RenderDocOptions,
    RenderedDoc, RenderedLine, READABLE_BODY_WIDTH,
};
use crate::model::{
    CommentBaseFilter, CommentFilterConfig, CommentSort, DriveComment, DriveFile, DriveUser,
};
use crate::ui::comments::{
    filter_and_sort_doc_comments, render_doc_comments_sidebar, AiSidebarContext,
    CommentComposerModal, CommentFilterCounts, CommentsSidebarState, DisplayComment,
};
use crate::ui::dashboard::{truncate_str, PILL_LEFT, PILL_RIGHT};
use crate::ui::images::{kitty_images_enabled, write_kitty_placeholder_row, LoadedDocImage};

/// Distinct visual-selection highlight tint (char-wise & line-wise Visual mode).
pub const SELECTION_TINT_BG: Color = Color::Rgb(58, 76, 112);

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

// ---------------------------------------------------------------------------
// Upgraded Tabs & Outline Modal (`o`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutlineSection {
    Tabs,
    #[default]
    Outline,
}

#[derive(Debug, Clone)]
pub struct TabModalItem {
    pub tab_idx: usize,
    pub title: String,
    pub nesting: usize,
}

#[derive(Debug, Clone)]
pub struct HeadingModalItem {
    pub block_idx: usize,
    pub level: u8,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlineModalAction {
    None,
    Close,
    SelectTab(usize),
    JumpHeading(usize),
}

/// Tabs & Outline modal (`o`) with `/` live search, `Tab`/`Shift+Tab` section switching,
/// `d`/`u`/`PageUp`/`PageDown`/`g`/`G`, current heading pre-selection, and `(current)` tab marker.
#[derive(Debug, Clone, Default)]
pub struct OutlineModal {
    pub open: bool,
    pub section: OutlineSection,
    pub tabs: Vec<TabModalItem>,
    pub headings: Vec<HeadingModalItem>,
    pub cursor: usize,
    pub scroll: usize,
    pub search: String,
    pub searching: bool,
}

impl OutlineModal {
    pub fn open_for(&mut self, doc: &ParsedDocument, active_tab: usize, current_block_idx: usize) {
        self.open = true;
        self.search.clear();
        self.searching = false;
        self.scroll = 0;
        self.tabs.clear();
        self.headings.clear();

        if doc.tabs.len() > 1 {
            for (i, t) in doc.tabs.iter().enumerate() {
                self.tabs.push(TabModalItem {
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
                self.headings.push(HeadingModalItem {
                    block_idx: *block_idx,
                    level: *level,
                    title: title.clone(),
                });
            }
        }

        if !self.headings.is_empty() {
            self.section = OutlineSection::Outline;
            // Pre-select the heading at or immediately before current_block_idx
            self.cursor = self
                .headings
                .iter()
                .rposition(|h| h.block_idx <= current_block_idx)
                .unwrap_or(0);
        } else if !self.tabs.is_empty() {
            self.section = OutlineSection::Tabs;
            self.cursor = active_tab.min(self.tabs.len() - 1);
        } else {
            self.section = OutlineSection::Outline;
            self.cursor = 0;
        }
    }

    fn visible_tabs(&self) -> Vec<usize> {
        let q = self.search.trim().to_ascii_lowercase();
        self.tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| q.is_empty() || t.title.to_ascii_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }

    fn visible_headings(&self) -> Vec<usize> {
        let q = self.search.trim().to_ascii_lowercase();
        self.headings
            .iter()
            .enumerate()
            .filter(|(_, h)| q.is_empty() || h.title.to_ascii_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }

    fn active_len(&self) -> usize {
        match self.section {
            OutlineSection::Tabs => self.visible_tabs().len(),
            OutlineSection::Outline => self.visible_headings().len(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> OutlineModalAction {
        if !self.open {
            return OutlineModalAction::None;
        }

        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.search.clear();
                    self.searching = false;
                    self.cursor = 0;
                    self.scroll = 0;
                }
                KeyCode::Enter => {
                    self.searching = false;
                }
                KeyCode::Backspace => {
                    self.search.pop();
                    self.cursor = 0;
                    self.scroll = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.search.push(c);
                    self.cursor = 0;
                    self.scroll = 0;
                }
                _ => {}
            }
            return OutlineModalAction::None;
        }

        let len = self.active_len();
        if len > 0 {
            self.cursor = self.cursor.min(len - 1);
        } else {
            self.cursor = 0;
        }

        match key.code {
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.cursor = 0;
                    self.scroll = 0;
                    OutlineModalAction::None
                } else {
                    self.open = false;
                    OutlineModalAction::Close
                }
            }
            KeyCode::Char('q') | KeyCode::Char('o') => {
                self.open = false;
                OutlineModalAction::Close
            }
            KeyCode::Char('/') => {
                self.searching = true;
                OutlineModalAction::None
            }
            KeyCode::Tab | KeyCode::BackTab if !self.tabs.is_empty() => {
                self.section = match self.section {
                    OutlineSection::Tabs => OutlineSection::Outline,
                    OutlineSection::Outline => OutlineSection::Tabs,
                };
                self.cursor = 0;
                self.scroll = 0;
                OutlineModalAction::None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.cursor = (self.cursor + 1).min(len - 1);
                }
                OutlineModalAction::None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                OutlineModalAction::None
            }
            KeyCode::Char('d') | KeyCode::PageDown => {
                if len > 0 {
                    self.cursor = (self.cursor + 10).min(len - 1);
                }
                OutlineModalAction::None
            }
            KeyCode::Char('u') | KeyCode::PageUp => {
                self.cursor = self.cursor.saturating_sub(10);
                OutlineModalAction::None
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.cursor = 0;
                OutlineModalAction::None
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.cursor = len.saturating_sub(1);
                OutlineModalAction::None
            }
            KeyCode::Enter => {
                self.open = false;
                match self.section {
                    OutlineSection::Tabs => {
                        let vis = self.visible_tabs();
                        vis.get(self.cursor)
                            .and_then(|&i| self.tabs.get(i))
                            .map(|t| OutlineModalAction::SelectTab(t.tab_idx))
                            .unwrap_or(OutlineModalAction::Close)
                    }
                    OutlineSection::Outline => {
                        let vis = self.visible_headings();
                        vis.get(self.cursor)
                            .and_then(|&i| self.headings.get(i))
                            .map(|h| OutlineModalAction::JumpHeading(h.block_idx))
                            .unwrap_or(OutlineModalAction::Close)
                    }
                }
            }
            _ => OutlineModalAction::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, active_tab: usize) {
        if !self.open {
            return;
        }
        let max_items = self.tabs.len().max(self.headings.len());
        let h = (max_items as u16 + 7).clamp(10, area.height.saturating_sub(4));
        let rect = centered_fixed_rect(68, h, area);
        Clear.render(rect, buf);

        let title = if self.tabs.is_empty() {
            " Document Outline "
        } else {
            " Tabs & Document Outline "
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

        if inner.height < 4 || inner.width < 20 {
            return;
        }

        let mut list_y = inner.y;
        if !self.tabs.is_empty() {
            let tab_btn = |lbl: &str, active: bool| -> Vec<Span<'static>> {
                if active {
                    vec![
                        Span::styled(PILL_LEFT, Style::default().fg(theme::MOCHA_BLUE)),
                        Span::styled(
                            lbl.to_string(),
                            Style::default()
                                .fg(theme::MOCHA_CRUST)
                                .bg(theme::MOCHA_BLUE)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(PILL_RIGHT, Style::default().fg(theme::MOCHA_BLUE)),
                    ]
                } else {
                    vec![Span::styled(format!(" {lbl} "), theme::dim_style())]
                }
            };
            let mut spans = vec![Span::raw(" ")];
            spans.extend(tab_btn(
                &format!("Tabs ({})", self.visible_tabs().len()),
                self.section == OutlineSection::Tabs,
            ));
            spans.push(Span::raw("  "));
            spans.extend(tab_btn(
                &format!("Outline ({})", self.visible_headings().len()),
                self.section == OutlineSection::Outline,
            ));
            spans.push(Span::styled("  [Tab switch]", theme::dim_style()));
            Paragraph::new(Line::from(spans))
                .render(Rect::new(inner.x, list_y, inner.width, 1), buf);
            list_y += 2;
        }

        let list_h = inner
            .y
            .saturating_add(inner.height.saturating_sub(1))
            .saturating_sub(list_y);
        let list_rect = Rect::new(inner.x, list_y, inner.width, list_h);
        let footer_rect = Rect::new(
            inner.x + 1,
            inner.y + inner.height.saturating_sub(1),
            inner.width.saturating_sub(2),
            1,
        );

        let needle = self.search.trim();
        let hi_style = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_YELLOW)
            .add_modifier(Modifier::BOLD);

        let lines: Vec<Line<'static>> = match self.section {
            OutlineSection::Tabs => {
                let vis = self.visible_tabs();
                if vis.is_empty() {
                    vec![Line::from(Span::styled(
                        "  No matching tabs.",
                        theme::dim_style(),
                    ))]
                } else {
                    self.cursor = self.cursor.min(vis.len() - 1);
                    vis.iter()
                        .enumerate()
                        .map(|(vi, &ti)| {
                            let t = &self.tabs[ti];
                            let sel = vi == self.cursor;
                            let bg = if sel {
                                theme::MOCHA_SURFACE0
                            } else {
                                Color::Reset
                            };
                            let indent = "  ".repeat(t.nesting);
                            let child_pfx = if t.nesting > 0 { "↳ " } else { "" };
                            let mut spans = vec![
                                Span::styled(
                                    if sel { "▶ " } else { "  " },
                                    Style::default()
                                        .fg(theme::MOCHA_BLUE)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    format!("{indent}{child_pfx}{}: ", t.tab_idx + 1),
                                    Style::default().fg(theme::MOCHA_SUBTEXT0).bg(bg),
                                ),
                            ];
                            spans.extend(highlight_search_spans(
                                &t.title,
                                needle,
                                theme::text_style().bg(bg).add_modifier(Modifier::BOLD),
                                hi_style,
                            ));
                            if t.tab_idx == active_tab {
                                spans.push(Span::styled(
                                    " (current)",
                                    Style::default().fg(theme::MOCHA_BLUE).bg(bg),
                                ));
                            }
                            Line::from(spans).style(Style::default().bg(bg))
                        })
                        .collect()
                }
            }
            OutlineSection::Outline => {
                let vis = self.visible_headings();
                if vis.is_empty() {
                    vec![Line::from(Span::styled(
                        "  No matching headings.",
                        theme::dim_style(),
                    ))]
                } else {
                    self.cursor = self.cursor.min(vis.len() - 1);
                    vis.iter()
                        .enumerate()
                        .map(|(vi, &hi)| {
                            let h_item = &self.headings[hi];
                            let sel = vi == self.cursor;
                            let bg = if sel {
                                theme::MOCHA_SURFACE0
                            } else {
                                Color::Reset
                            };
                            let indent = "  ".repeat(h_item.level.saturating_sub(1) as usize);
                            let h_color = match h_item.level {
                                1 => theme::MOCHA_MAUVE,
                                2 => theme::MOCHA_BLUE,
                                3 => theme::MOCHA_SAPPHIRE,
                                _ => theme::MOCHA_SUBTEXT1,
                            };
                            let mut spans = vec![
                                Span::styled(
                                    if sel { "▶ " } else { "  " },
                                    Style::default()
                                        .fg(theme::MOCHA_BLUE)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    format!("{indent}H{} ", h_item.level),
                                    Style::default()
                                        .fg(h_color)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                            ];
                            spans.extend(highlight_search_spans(
                                &h_item.title,
                                needle,
                                theme::text_style().bg(bg),
                                hi_style,
                            ));
                            Line::from(spans).style(Style::default().bg(bg))
                        })
                        .collect()
                }
            }
        };

        let vh = usize::from(list_h).max(1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + vh {
            self.scroll = self.cursor + 1 - vh;
        }
        Paragraph::new(lines)
            .scroll((self.scroll as u16, 0))
            .render(list_rect, buf);

        let footer_line = if self.searching {
            Line::from(vec![
                Span::styled(
                    "/",
                    Style::default()
                        .fg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(self.search.clone(), theme::text_style()),
                Span::styled("▏", Style::default().fg(theme::MOCHA_BLUE)),
                Span::styled("  ↵: apply · Esc: clear", theme::dim_style()),
            ])
        } else if !self.search.is_empty() {
            Line::from(vec![
                Span::styled(
                    format!("/{} ", self.search),
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("↵: jump · Esc: clear · j/k/u/d/g/G", theme::dim_style()),
            ])
        } else {
            Line::from(Span::styled(
                "↵ Jump · / Search · Tab Section · j/k/u/d/g/G · Esc Close",
                theme::dim_style(),
            ))
        };
        Paragraph::new(footer_line).render(footer_rect, buf);
    }
}

// ---------------------------------------------------------------------------
// Complete `DocPageState`
// ---------------------------------------------------------------------------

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
    pub desired_col: usize,
    pub h_offset: usize,
    pub scroll: usize,
    pub view_height: usize,
    pub prose_width: usize,
    pub visual: DocVisualMode,
    pub folded_headings: HashSet<usize>,
    pub show_suggestions: bool,
    pub pending_find_char: bool,
    pub last_find: Option<char>,

    // In-doc search (per-match inline spans!)
    pub search_query: Option<String>,
    pub search_whole_word: bool,
    pub search_spans: Vec<(usize, usize, usize)>,
    pub search_match_idx: usize,

    // Comments state
    pub comments: Vec<DriveComment>,
    pub comment_cfg: CommentFilterConfig,
    pub comment_cursor: usize,
    pub comment_anchors: HashMap<String, usize>,
    /// Map of `comment_id -> tab_idx` across all tabs.
    pub all_tab_anchors: HashMap<String, usize>,
    pub displayed_comments: Vec<DisplayComment>,
    pub comments_sidebar: CommentsSidebarState,

    // Cached render
    pub last_render_width: usize,
    pub rendered: RenderedDoc,
    pub doc_version: u64,
    render_cache_key: DocRenderCacheKey,
    cached_hyperlinks: Vec<String>,
    pub outline_modal: OutlineModal,
    /// Active in-TUI WYSIWYG Vim Editor (`Some` when Edit Mode is toggled on via `M` or `i`).
    pub editor: Option<DocEditorState>,
    /// Per-document serialized flush queue (persists across Viewing <-> Editing toggles so
    /// sticky error banners and queued batches stay intact!).
    pub flush_state: DocFlushState,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct DocRenderCacheKey {
    width: usize,
    cell_px: (u16, u16),
    active_tab: usize,
    doc_version: u64,
    editor_version: u64,
    editor_active: bool,
    show_suggestions: bool,
    comment_cfg: CommentFilterConfig,
    folded_count: usize,
    loaded_images_count: usize,
    comments_count: usize,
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
        let default_opts = RenderDocOptions {
            kitty_images_enabled: kitty_images_enabled(),
            cell_px: (8, 16),
            ..Default::default()
        };
        let rendered = if let Some(tab) = doc.tabs.first() {
            render_doc_tab_with_options(
                tab,
                READABLE_BODY_WIDTH,
                &HashSet::new(),
                show_suggestions,
                &default_opts,
                &mut links,
            )
        } else {
            RenderedDoc {
                lines: Vec::new(),
                block_to_line: HashMap::new(),
                image_slots: HashMap::new(),
                computed_table_col_widths: HashMap::new(),
            }
        };
        let clamped_line = initial_line.min(rendered.lines.len().saturating_sub(1));
        let cfg = CommentFilterConfig {
            hide_suggested_edits: !show_suggestions,
            ..Default::default()
        };
        let mut st = Self {
            file,
            doc,
            active_tab: 0,
            pane_mode,
            user_overrode_pane: false,
            cursor_line: clamped_line,
            cursor_col: 0,
            desired_col: 0,
            h_offset: 0,
            scroll: clamped_line.saturating_sub(4),
            view_height: 24,
            prose_width: READABLE_BODY_WIDTH,
            visual: DocVisualMode::None,
            folded_headings: HashSet::new(),
            show_suggestions,
            pending_find_char: false,
            last_find: None,
            search_query: None,
            search_whole_word: false,
            search_spans: Vec::new(),
            search_match_idx: 0,
            comments,
            comment_cfg: cfg,
            comment_cursor: 0,
            comment_anchors: HashMap::new(),
            all_tab_anchors: HashMap::new(),
            displayed_comments: Vec::new(),
            comments_sidebar: CommentsSidebarState::default(),
            last_render_width: READABLE_BODY_WIDTH,
            rendered,
            doc_version: 1,
            render_cache_key: DocRenderCacheKey::default(),
            cached_hyperlinks: links.urls().to_vec(),
            outline_modal: OutlineModal::default(),
            editor: None,
            flush_state: DocFlushState::default(),
        };
        st.clamp_cursor_to_selectable();
        st.recompute_all_tab_anchors();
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
        self.recompute_all_tab_anchors();
        self.recompute_comment_views(me);
        self.invalidate_render_cache();
    }

    /// Match comments against every tab's raw plain text so multi-tab counts and cross-tab jumps work.
    pub fn recompute_all_tab_anchors(&mut self) {
        self.all_tab_anchors.clear();
        if self.doc.tabs.is_empty() {
            return;
        }
        let tab_texts: Vec<String> = self
            .doc
            .tabs
            .iter()
            .map(|tab| {
                tab.blocks
                    .iter()
                    .filter_map(|b| match b {
                        DocBlock::Paragraph(p) => Some(p.plain_text(true)),
                        DocBlock::Table { rows, .. } => Some(
                            rows.iter()
                                .flat_map(|r| r.iter().map(|c| c.plain_text(true)))
                                .collect::<Vec<_>>()
                                .join(" "),
                        ),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase()
            })
            .collect();

        for c in &self.comments {
            if c.deleted {
                continue;
            }
            let Some(q) = c.quoted_text() else {
                continue;
            };
            let needle = q
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if needle.len() < 2 {
                continue;
            }
            if let Some(tab_idx) = tab_texts.iter().position(|t| t.contains(&needle)) {
                self.all_tab_anchors.insert(c.id.clone(), tab_idx);
            }
        }
    }

    pub fn open_comment_counts(&self) -> (usize, usize) {
        let doc_open = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved)
            .count();
        if self.doc.tabs.len() <= 1 {
            return (doc_open, doc_open);
        }
        let tab_open = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved)
            .filter(|c| match self.all_tab_anchors.get(&c.id) {
                Some(&t) => t == self.active_tab,
                None => true,
            })
            .count();
        (tab_open, doc_open)
    }

    pub fn compute_filter_counts(&self, me: Option<&DriveUser>) -> CommentFilterCounts {
        let multi = self.doc.tabs.len() > 1;
        let active_tab = self.active_tab;
        let in_scope = |c: &DriveComment| -> bool {
            if !multi || self.comment_cfg.all_tabs {
                true
            } else {
                match self.all_tab_anchors.get(&c.id) {
                    Some(&t) => t == active_tab,
                    None => true,
                }
            }
        };
        let open_only = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved && in_scope(c))
            .count();
        let open_and_resolved = self
            .comments
            .iter()
            .filter(|c| !c.deleted && in_scope(c))
            .count();
        let for_you = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved && in_scope(c) && c.is_for_user(me))
            .count();
        let all_tabs = self
            .comments
            .iter()
            .filter(|c| !c.deleted && !c.resolved)
            .count();
        CommentFilterCounts {
            open_only,
            open_and_resolved,
            for_you,
            all_tabs,
        }
    }

    pub fn apply_comment_filter_config(
        &mut self,
        cfg: CommentFilterConfig,
        me: Option<&DriveUser>,
    ) {
        let sugg_changed = self.show_suggestions == cfg.hide_suggested_edits;
        self.comment_cfg = cfg;
        self.show_suggestions = !cfg.hide_suggested_edits;
        if cfg.base == CommentBaseFilter::Hidden {
            self.pane_mode = DocPaneMode::DocFullWidth;
            self.user_overrode_pane = true;
        } else if self.pane_mode == DocPaneMode::DocFullWidth {
            self.pane_mode = DocPaneMode::DocSplit;
        }
        self.recompute_comment_views(me);
        self.invalidate_render_cache();
        if sugg_changed {
            let mut dummy = HyperlinkRegistry::new();
            self.re_render(self.last_render_width, me, &mut dummy);
        }
    }

    pub fn re_render(
        &mut self,
        width: usize,
        me: Option<&DriveUser>,
        hyperlinks: &mut HyperlinkRegistry,
    ) {
        self.re_render_with_images(width, me, &HashMap::new(), (8, 16), hyperlinks);
    }

    /// Enter In-Place WYSIWYG Edit Mode (`M` -> Normal, `i` -> Insert, or carrying Viewing Visual
    /// selection straight into `EDIT · VISUAL`!), capturing locked table column widths.
    pub fn enter_edit_mode(&mut self, start_insert: bool) {
        let Some(tab) = self.doc.tabs.get(self.active_tab) else {
            return;
        };
        let locked_widths = self.rendered.computed_table_col_widths.clone();

        // Map Viewing cursor block_idx to nearest editable paragraph index
        let block_to_para = |block_idx: usize| -> usize {
            let mut count = 0usize;
            for (bi, b) in tab.blocks.iter().enumerate() {
                if bi == block_idx {
                    return count;
                }
                match b {
                    DocBlock::Paragraph(_) => count += 1,
                    DocBlock::Table { rows, .. } => {
                        for row in rows {
                            for cell in row {
                                count += cell.paragraphs.len();
                            }
                        }
                    }
                    _ => {}
                }
            }
            count.saturating_sub(1)
        };

        let cur_block = self
            .rendered
            .lines
            .get(self.cursor_line)
            .map(|l| l.block_idx)
            .unwrap_or(0);
        let cur_para_idx = block_to_para(cur_block);
        let cur_char_col = self
            .rendered
            .lines
            .get(self.cursor_line)
            .map(|rl| {
                let first_sel = rl.first_selectable_col().unwrap_or(0);
                self.cursor_col.saturating_sub(first_sel)
            })
            .unwrap_or(0);

        let initial_mode = match self.visual {
            DocVisualMode::Char {
                anchor_line,
                anchor_col,
            } => {
                let a_block = self
                    .rendered
                    .lines
                    .get(anchor_line)
                    .map(|l| l.block_idx)
                    .unwrap_or(cur_block);
                let a_para = block_to_para(a_block);
                let a_char = self
                    .rendered
                    .lines
                    .get(anchor_line)
                    .map(|rl| {
                        let first_sel = rl.first_selectable_col().unwrap_or(0);
                        anchor_col.saturating_sub(first_sel)
                    })
                    .unwrap_or(0);
                DocEditorMode::VisualChar {
                    anchor_p: a_para,
                    anchor_c: a_char,
                }
            }
            DocVisualMode::Line { anchor_line } => {
                let a_block = self
                    .rendered
                    .lines
                    .get(anchor_line)
                    .map(|l| l.block_idx)
                    .unwrap_or(cur_block);
                DocEditorMode::VisualLine {
                    anchor_p: block_to_para(a_block),
                }
            }
            DocVisualMode::None => {
                if start_insert {
                    DocEditorMode::Insert
                } else {
                    DocEditorMode::Normal
                }
            }
        };

        self.visual = DocVisualMode::None;
        let mut ed = DocEditorState::from_tab(
            self.active_tab,
            tab,
            cur_para_idx,
            cur_char_col,
            initial_mode,
            locked_widths,
        );
        ed.view_height = self.view_height.max(8);
        self.editor = Some(ed);
    }

    pub fn invalidate_render_cache(&mut self) {
        self.doc_version = self.doc_version.wrapping_add(1);
        self.render_cache_key = DocRenderCacheKey::default();
    }

    /// Cached render gate called on every frame: skips expensive 2-pass full-document AST layout
    /// on cursor moves, scrolling, and 80ms blink ticks (0.05ms cache hit instead of 50-150ms)!
    pub fn ensure_rendered_with_images(
        &mut self,
        width: usize,
        me: Option<&DriveUser>,
        loaded_images: &HashMap<String, LoadedDocImage>,
        cell_px: (u16, u16),
        hyperlinks: &mut HyperlinkRegistry,
    ) {
        let key = DocRenderCacheKey {
            width,
            cell_px,
            active_tab: self.active_tab,
            doc_version: self.doc_version,
            editor_version: self.editor.as_ref().map(|e| e.edit_version).unwrap_or(0),
            editor_active: self.editor.is_some(),
            show_suggestions: self.show_suggestions,
            comment_cfg: self.comment_cfg,
            folded_count: self.folded_headings.len(),
            loaded_images_count: loaded_images.len(),
            comments_count: self.comments.len(),
        };
        if key == self.render_cache_key && !self.rendered.lines.is_empty() {
            // Replay cached OSC 8 hyperlink URLs in exact registration order so underline tags match!
            for url in &self.cached_hyperlinks {
                hyperlinks.register(url.clone());
            }
            if let Some(ed) = &self.editor {
                if let Some((li, sc)) =
                    locate_editor_cursor(&self.rendered, ed.cursor_p, ed.cursor_c)
                {
                    self.cursor_line = li;
                    self.cursor_col = sc;
                }
            }
            return;
        }

        let mut local_links = HyperlinkRegistry::new();
        self.re_render_with_images(width, me, loaded_images, cell_px, &mut local_links);
        self.cached_hyperlinks = local_links.urls().to_vec();
        for url in &self.cached_hyperlinks {
            hyperlinks.register(url.clone());
        }
        self.render_cache_key = key;
    }

    pub fn re_render_with_images(
        &mut self,
        width: usize,
        me: Option<&DriveUser>,
        loaded_images: &HashMap<String, LoadedDocImage>,
        cell_px: (u16, u16),
        hyperlinks: &mut HyperlinkRegistry,
    ) {
        // Anchor cursor to its source block_idx so width changes don't jump scroll!
        let prev_block = self
            .rendered
            .lines
            .get(self.cursor_line)
            .map(|l| l.block_idx);

        self.last_render_width = width;
        let dims: HashMap<String, (u32, u32)> = loaded_images
            .iter()
            .map(|(k, v)| (k.clone(), (v.width_px, v.height_px)))
            .collect();

        // In-Place WYSIWYG Editing render path: materialize live edits into tab AST!
        if self.editor.is_some() {
            if let Some(orig_tab) = self.doc.tabs.get(self.active_tab).cloned() {
                let (live_tab, para_map, locked_widths, ed_cursor) = {
                    let ed = self.editor.as_ref().unwrap();
                    let (lt, pm) = ed.materialize_live_tab(&orig_tab);
                    (
                        lt,
                        pm,
                        ed.locked_table_col_widths.clone(),
                        (ed.cursor_p, ed.cursor_c),
                    )
                };
                let folded_hidden = self.compute_folded_hidden_comments(&live_tab);
                let final_opts = RenderDocOptions {
                    kitty_images_enabled: kitty_images_enabled(),
                    cell_px,
                    block_comment_badges: HashMap::new(),
                    folded_hidden_comments: folded_hidden,
                    loaded_image_dims: dims,
                    locked_table_col_widths: locked_widths,
                    editor_para_map: para_map,
                };
                self.rendered = render_doc_tab_with_options(
                    &live_tab,
                    width,
                    &HashSet::new(), // unfold headings while editing so cursor is always visible
                    false,
                    &final_opts,
                    hyperlinks,
                );
                // Populate wrapped_line_map for exact `gj`/`gk` display-line motion!
                let mut wmap: Vec<(usize, usize, usize)> = Vec::new();
                for rl in &self.rendered.lines {
                    let mut p_opt: Option<(usize, usize, usize)> = None;
                    for slot in &rl.editor_pos_map {
                        if let Some((ep, ec)) = *slot {
                            p_opt = match p_opt {
                                None => Some((ep, ec, ec + 1)),
                                Some((p0, lo, hi)) if p0 == ep => {
                                    Some((p0, lo.min(ec), hi.max(ec + 1)))
                                }
                                Some(other) => Some(other),
                            };
                        }
                    }
                    if let Some(triple) = p_opt {
                        wmap.push(triple);
                    } else if let Some(&(_, ep)) = rl.empty_editor_slots.first() {
                        wmap.push((ep, 0, 0));
                    }
                }
                if let Some(ed) = &mut self.editor {
                    ed.wrapped_line_map = wmap;
                }

                if let Some((li, sc)) =
                    locate_editor_cursor(&self.rendered, ed_cursor.0, ed_cursor.1)
                {
                    self.cursor_line = li;
                    self.cursor_col = sc;
                }
            }
            if let Some(q) = self.search_query.clone() {
                self.recompute_search_spans(&q);
            }
            return;
        }

        // Pass 1: render to anchor comments cleanly, then compute inline badges & folded rollups
        if let Some(tab) = self.doc.tabs.get(self.active_tab) {
            let base_opts = RenderDocOptions {
                kitty_images_enabled: kitty_images_enabled(),
                cell_px,
                loaded_image_dims: dims.clone(),
                ..Default::default()
            };
            let mut dummy = HyperlinkRegistry::new();
            let draft = render_doc_tab_with_options(
                tab,
                width,
                &self.folded_headings,
                self.show_suggestions,
                &base_opts,
                &mut dummy,
            );
            let anchors = anchor_comments_to_lines(&self.comments, &draft);
            let mut block_badges: HashMap<usize, Vec<usize>> = HashMap::new();
            if self.comment_cfg.base != CommentBaseFilter::Hidden {
                for (idx, c) in self.comments.iter().enumerate() {
                    if c.deleted {
                        continue;
                    }
                    if self.comment_cfg.base == CommentBaseFilter::OpenOnly && c.resolved {
                        continue;
                    }
                    if self.comment_cfg.for_you_only && !c.is_for_user(me) {
                        continue;
                    }
                    if let Some(&line_i) = anchors.get(&c.id) {
                        if let Some(rl) = draft.lines.get(line_i) {
                            block_badges.entry(rl.block_idx).or_default().push(idx + 1);
                        }
                    }
                }
            }
            let folded_hidden = self.compute_folded_hidden_comments(tab);

            let final_opts = RenderDocOptions {
                kitty_images_enabled: kitty_images_enabled(),
                cell_px,
                block_comment_badges: block_badges,
                folded_hidden_comments: folded_hidden,
                loaded_image_dims: dims,
                ..Default::default()
            };
            self.rendered = render_doc_tab_with_options(
                tab,
                width,
                &self.folded_headings,
                self.show_suggestions,
                &final_opts,
                hyperlinks,
            );
        }

        if let Some(pb) = prev_block {
            if self.cursor_line >= self.rendered.lines.len() {
                if let Some(&mapped) = self.rendered.block_to_line.get(&pb) {
                    self.cursor_line = mapped;
                }
            }
        }
        if !self.rendered.lines.is_empty() {
            self.cursor_line = self.cursor_line.min(self.rendered.lines.len() - 1);
        } else {
            self.cursor_line = 0;
        }
        self.clamp_cursor_to_selectable();
        self.recompute_comment_views(me);
        if let Some(q) = self.search_query.clone() {
            self.recompute_search_spans(&q);
        }
    }

    fn compute_folded_hidden_comments(
        &self,
        tab: &crate::docs::ast::ParsedDocTab,
    ) -> HashMap<usize, usize> {
        let mut out = HashMap::new();
        if self.folded_headings.is_empty() {
            return out;
        }
        for &h_idx in &self.folded_headings {
            let Some(h_lvl) = tab.blocks.get(h_idx).and_then(DocBlock::heading_level) else {
                continue;
            };
            let mut end_idx = tab.blocks.len();
            for (bi, b) in tab.blocks.iter().enumerate().skip(h_idx + 1) {
                if let Some(l) = b.heading_level() {
                    if l <= h_lvl {
                        end_idx = bi;
                        break;
                    }
                }
            }
            let hidden_text = tab.blocks[h_idx + 1..end_idx]
                .iter()
                .filter_map(|b| match b {
                    DocBlock::Paragraph(p) => Some(p.plain_text(true)),
                    DocBlock::Table { rows, .. } => Some(
                        rows.iter()
                            .flat_map(|r| r.iter().map(|c| c.plain_text(true)))
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if hidden_text.is_empty() {
                continue;
            }
            let count = self
                .comments
                .iter()
                .filter(|c| !c.deleted && !c.resolved)
                .filter(|c| {
                    c.quoted_text().is_some_and(|qt| {
                        let n = qt
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_ascii_lowercase();
                        n.len() >= 2 && hidden_text.contains(&n)
                    })
                })
                .count();
            if count > 0 {
                out.insert(h_idx, count);
            }
        }
        out
    }

    pub fn recompute_comment_views(&mut self, me: Option<&DriveUser>) {
        let prev_selected_id = self.selected_comment().map(|c| c.id.clone());
        self.comment_anchors = anchor_comments_to_lines(&self.comments, &self.rendered);
        let multi = self.doc.tabs.len() > 1;
        self.displayed_comments = filter_and_sort_doc_comments(
            &self.comments,
            &self.comment_anchors,
            &self.all_tab_anchors,
            self.active_tab,
            multi,
            self.comment_cfg,
            me,
        );
        if let Some(prev_id) = prev_selected_id {
            if let Some(pos) = self
                .displayed_comments
                .iter()
                .position(|d| d.comment.id == prev_id)
            {
                self.comment_cursor = pos;
                return;
            }
        }
        if !self.displayed_comments.is_empty() {
            self.comment_cursor = self.comment_cursor.min(self.displayed_comments.len() - 1);
        } else {
            self.comment_cursor = 0;
        }
    }

    /// Sync comments sidebar cursor to nearest anchor on doc scroll — ONLY when sorted in
    /// `DocumentOrder` (keep selection stable when sorted `Newest`!).
    pub fn sync_comment_to_cursor(&mut self) {
        if self.comment_cfg.sort == CommentSort::Newest {
            return;
        }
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
            if dist <= 12 && idx != self.comment_cursor {
                self.comment_cursor = idx;
                self.comments_sidebar.selected_msg_idx = 0;
                self.comments_sidebar.msg_explicitly_focused = false;
            }
        }
    }

    /// Sync the document cursor to the currently selected comment's anchor line (or switch tab!).
    pub fn sync_cursor_to_comment(&mut self, me: Option<&DriveUser>) {
        let Some(dc) = self.displayed_comments.get(self.comment_cursor).cloned() else {
            return;
        };
        if let Some(tab_idx) = dc.anchor_tab_idx {
            if tab_idx != self.active_tab && tab_idx < self.doc.tabs.len() {
                let cid = dc.comment.id.clone();
                self.switch_tab(tab_idx, me);
                if let Some(pos) = self
                    .displayed_comments
                    .iter()
                    .position(|d| d.comment.id == cid)
                {
                    self.comment_cursor = pos;
                }
            }
        }
        if let Some(line_idx) = self
            .displayed_comments
            .get(self.comment_cursor)
            .and_then(|d| d.anchor_order)
        {
            if line_idx < self.rendered.lines.len() {
                self.cursor_line = line_idx;
                self.clamp_cursor_to_selectable();
            }
        }
    }

    /// Select next (`forward = true`, `J`) or previous (`forward = false`, `K`) visible comment
    /// thread from EITHER column: auto-reveals/upgrades Comments if hidden, expands thread,
    /// scrolls sidebar to it, and syncs doc cursor to anchor.
    pub fn step_comment_thread(&mut self, forward: bool, me: Option<&DriveUser>) -> bool {
        // Auto-reveal Comments column if hidden
        if self.pane_mode == DocPaneMode::DocFullWidth {
            self.pane_mode = DocPaneMode::DocSplit;
            self.user_overrode_pane = true;
        }
        if self.comment_cfg.base == CommentBaseFilter::Hidden {
            self.comment_cfg.base = CommentBaseFilter::OpenOnly;
            self.recompute_comment_views(me);
        }
        // Auto-upgrade OpenOnly -> OpenAndResolved if 0 open comments but >0 resolved
        if self.displayed_comments.is_empty()
            && self.comment_cfg.base == CommentBaseFilter::OpenOnly
            && self.comments.iter().any(|c| !c.deleted && c.resolved)
        {
            self.comment_cfg.base = CommentBaseFilter::OpenAndResolved;
            self.recompute_comment_views(me);
        }
        let n = self.displayed_comments.len();
        if n == 0 {
            return false;
        }
        if forward {
            self.comment_cursor = (self.comment_cursor + 1) % n;
        } else {
            self.comment_cursor = (self.comment_cursor + n - 1) % n;
        }
        self.comments_sidebar.selected_msg_idx = 0;
        self.comments_sidebar.msg_explicitly_focused = false;
        if let Some(item) = self.displayed_comments.get(self.comment_cursor).cloned() {
            self.comments_sidebar.expand_thread(&item);
        }
        self.comments_sidebar.pending_scroll_to_selected = true;
        self.comments_sidebar.scroll_to_thread(self.comment_cursor);
        self.sync_cursor_to_comment(me);
        true
    }

    pub fn adjust_prose_width(&mut self, delta: isize, me: Option<&DriveUser>) {
        let old_block = self
            .rendered
            .lines
            .get(self.cursor_line)
            .map(|l| l.block_idx);
        let new_w = if delta >= 0 {
            self.prose_width.saturating_add(delta as usize)
        } else {
            self.prose_width.saturating_sub(delta.unsigned_abs())
        }
        .clamp(40, 220);
        self.prose_width = new_w;
        let mut dummy = HyperlinkRegistry::new();
        self.re_render(new_w, me, &mut dummy);
        if let Some(b) = old_block {
            self.jump_to_block(b);
        }
    }

    pub fn switch_tab(&mut self, tab_idx: usize, me: Option<&DriveUser>) {
        if tab_idx < self.doc.tabs.len() {
            self.active_tab = tab_idx;
            self.cursor_line = 0;
            self.cursor_col = 0;
            self.desired_col = 0;
            self.h_offset = 0;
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

    /// Auto-unfold any enclosing collapsed headings when jumping to `block_idx` from Outline!
    pub fn unfold_enclosing_headings(&mut self, target_block_idx: usize, me: Option<&DriveUser>) {
        let Some(tab) = self.doc.tabs.get(self.active_tab) else {
            return;
        };
        let target_lvl = tab
            .blocks
            .get(target_block_idx)
            .and_then(DocBlock::heading_level)
            .unwrap_or(7);
        let mut to_unfold = Vec::new();
        let mut min_lvl = target_lvl;
        for bi in (0..target_block_idx).rev() {
            if let Some(lvl) = tab.blocks[bi].heading_level() {
                if lvl < min_lvl {
                    if self.folded_headings.contains(&bi) {
                        to_unfold.push(bi);
                    }
                    min_lvl = lvl;
                }
            }
        }
        if !to_unfold.is_empty() {
            for bi in to_unfold {
                self.folded_headings.remove(&bi);
            }
            let mut dummy = HyperlinkRegistry::new();
            self.re_render(self.last_render_width, me, &mut dummy);
        }
    }

    pub fn jump_to_block(&mut self, block_idx: usize) {
        if let Some(&line_idx) = self.rendered.block_to_line.get(&block_idx) {
            self.cursor_line = line_idx.min(self.rendered.lines.len().saturating_sub(1));
            self.clamp_cursor_to_selectable();
        }
    }

    // -----------------------------------------------------------------------
    // Always-On Vim Normal & Visual Cursor Motions + Chrome Masking
    // -----------------------------------------------------------------------

    pub fn clamp_cursor_to_selectable(&mut self) {
        let Some(rl) = self.rendered.lines.get(self.cursor_line) else {
            self.cursor_col = 0;
            return;
        };
        if !rl.has_selectable_text() {
            self.cursor_col = 0;
            return;
        }
        let mask = &rl.selectable_char_mask;
        let target = if self.desired_col == usize::MAX {
            rl.last_selectable_col().unwrap_or(0)
        } else {
            self.desired_col.min(mask.len().saturating_sub(1))
        };
        if mask.get(target).copied().unwrap_or(false) {
            self.cursor_col = target;
            return;
        }
        // Snap to nearest selectable char (preferring forward, else backward)
        if let Some(fwd) = mask.iter().skip(target).position(|&b| b) {
            self.cursor_col = target + fwd;
        } else if let Some(bwd) = mask[..=target.min(mask.len().saturating_sub(1))]
            .iter()
            .rposition(|&b| b)
        {
            self.cursor_col = bwd;
        } else {
            self.cursor_col = 0;
        }
    }

    pub fn move_vertical(&mut self, delta: isize) {
        if self.rendered.lines.is_empty() {
            return;
        }
        let max_line = self.rendered.lines.len() - 1;
        self.cursor_line = if delta >= 0 {
            self.cursor_line
                .saturating_add(delta as usize)
                .min(max_line)
        } else {
            self.cursor_line.saturating_sub(delta.unsigned_abs())
        };
        self.clamp_cursor_to_selectable();
        self.sync_comment_to_cursor();
    }

    pub fn move_left(&mut self) {
        let Some(rl) = self.rendered.lines.get(self.cursor_line) else {
            return;
        };
        let mask = &rl.selectable_char_mask;
        let mut c = self.cursor_col;
        while c > 0 {
            c -= 1;
            if mask.get(c).copied().unwrap_or(false) {
                self.cursor_col = c;
                self.desired_col = c;
                self.auto_follow_h_offset();
                return;
            }
        }
    }

    pub fn move_right(&mut self) {
        let Some(rl) = self.rendered.lines.get(self.cursor_line) else {
            return;
        };
        let mask = &rl.selectable_char_mask;
        let mut c = self.cursor_col + 1;
        while c < mask.len() {
            if mask[c] {
                self.cursor_col = c;
                self.desired_col = c;
                self.auto_follow_h_offset();
                return;
            }
            c += 1;
        }
    }

    pub fn move_line_start_zero(&mut self) {
        self.h_offset = 0;
        if let Some(col) = self
            .rendered
            .lines
            .get(self.cursor_line)
            .and_then(RenderedLine::first_selectable_col)
        {
            self.cursor_col = col;
            self.desired_col = col;
        } else {
            self.cursor_col = 0;
            self.desired_col = 0;
        }
    }

    pub fn move_first_non_blank(&mut self) {
        if let Some(rl) = self.rendered.lines.get(self.cursor_line) {
            let pos = rl
                .plain_text
                .chars()
                .enumerate()
                .find(|&(i, ch)| {
                    rl.selectable_char_mask.get(i).copied().unwrap_or(false) && !ch.is_whitespace()
                })
                .map(|(i, _)| i)
                .or_else(|| rl.first_selectable_col())
                .unwrap_or(0);
            self.cursor_col = pos;
            self.desired_col = pos;
            self.auto_follow_h_offset();
        }
    }

    pub fn move_line_end(&mut self) {
        if let Some(col) = self
            .rendered
            .lines
            .get(self.cursor_line)
            .and_then(RenderedLine::last_selectable_col)
        {
            self.cursor_col = col;
            self.desired_col = usize::MAX;
            self.auto_follow_h_offset();
        }
    }

    pub fn move_line_first_non_blank(&mut self, delta: isize) {
        self.move_vertical(delta);
        self.move_first_non_blank();
    }

    pub fn pan_horizontal(&mut self, delta: isize) {
        if delta >= 0 {
            self.h_offset = self.h_offset.saturating_add(delta as usize);
        } else {
            self.h_offset = self.h_offset.saturating_sub(delta.unsigned_abs());
        }
    }

    fn auto_follow_h_offset(&mut self) {
        let vis_w = self.last_render_width.max(20);
        if self.cursor_col < self.h_offset {
            self.h_offset = self.cursor_col;
        } else if self.cursor_col >= self.h_offset + vis_w {
            self.h_offset = self.cursor_col + 1 - vis_w;
        }
    }

    pub fn half_page_lines(&self) -> isize {
        (self.view_height / 2).max(1) as isize
    }

    pub fn page_lines(&self) -> isize {
        ((self.view_height * 4) / 5).max(1) as isize
    }

    pub fn jump_paragraph(&mut self, forward: bool) {
        let n = self.rendered.lines.len();
        if n == 0 {
            return;
        }
        let is_blank = |i: usize| self.rendered.lines[i].selectable_text().trim().is_empty();
        let mut i = self.cursor_line;
        if forward {
            while i + 1 < n && is_blank(i) {
                i += 1;
            }
            while i + 1 < n && !is_blank(i) {
                i += 1;
            }
        } else {
            while i > 0 && is_blank(i) {
                i -= 1;
            }
            while i > 0 && !is_blank(i) {
                i -= 1;
            }
        }
        self.cursor_line = i;
        self.clamp_cursor_to_selectable();
        self.sync_comment_to_cursor();
    }

    pub fn move_word_forward(&mut self, big_word: bool) {
        let mut l = self.cursor_line;
        let mut c = self.cursor_col;
        let lines = &self.rendered.lines;
        if lines.is_empty() {
            return;
        }
        let cls = |ch: char| -> u8 {
            if ch.is_whitespace() {
                0
            } else if big_word || ch.is_alphanumeric() || ch == '_' {
                1
            } else {
                2
            }
        };

        let cur_chars: Vec<char> = lines[l].plain_text.chars().collect();
        let cur_mask = &lines[l].selectable_char_mask;
        let start_cls = cur_chars.get(c).map(|&ch| cls(ch)).unwrap_or(0);

        // Skip current class
        while c < cur_chars.len()
            && (!cur_mask.get(c).copied().unwrap_or(false) || cls(cur_chars[c]) == start_cls)
        {
            c += 1;
        }
        // Skip whitespace / chrome across lines
        loop {
            let chars: Vec<char> = lines[l].plain_text.chars().collect();
            let mask = &lines[l].selectable_char_mask;
            while c < chars.len() {
                if mask.get(c).copied().unwrap_or(false) && !chars[c].is_whitespace() {
                    self.cursor_line = l;
                    self.cursor_col = c;
                    self.desired_col = c;
                    self.auto_follow_h_offset();
                    self.sync_comment_to_cursor();
                    return;
                }
                c += 1;
            }
            if l + 1 >= lines.len() {
                return;
            }
            l += 1;
            c = 0;
        }
    }

    pub fn move_word_backward(&mut self, big_word: bool) {
        let lines = &self.rendered.lines;
        if lines.is_empty() {
            return;
        }
        let cls = |ch: char| -> u8 {
            if ch.is_whitespace() {
                0
            } else if big_word || ch.is_alphanumeric() || ch == '_' {
                1
            } else {
                2
            }
        };
        let mut l = self.cursor_line;
        let mut c_opt: Option<usize> = self.cursor_col.checked_sub(1);

        // Find last non-whitespace selectable char before cursor
        let (target_l, mut target_c) = loop {
            let chars: Vec<char> = lines[l].plain_text.chars().collect();
            let mask = &lines[l].selectable_char_mask;
            if let Some(mut c) = c_opt {
                c = c.min(chars.len().saturating_sub(1));
                loop {
                    if mask.get(c).copied().unwrap_or(false) && !chars[c].is_whitespace() {
                        break;
                    }
                    if c == 0 {
                        c_opt = None;
                        break;
                    }
                    c -= 1;
                }
                if c_opt.is_some() {
                    break (l, c);
                }
            }
            if l == 0 {
                return;
            }
            l -= 1;
            let prev_len = lines[l].plain_text.chars().count();
            c_opt = prev_len.checked_sub(1);
        };

        let chars: Vec<char> = lines[target_l].plain_text.chars().collect();
        let mask = &lines[target_l].selectable_char_mask;
        let target_cls = cls(chars[target_c]);
        while target_c > 0
            && mask.get(target_c - 1).copied().unwrap_or(false)
            && cls(chars[target_c - 1]) == target_cls
        {
            target_c -= 1;
        }
        self.cursor_line = target_l;
        self.cursor_col = target_c;
        self.desired_col = target_c;
        self.auto_follow_h_offset();
        self.sync_comment_to_cursor();
    }

    pub fn move_word_end(&mut self, big_word: bool) {
        let lines = &self.rendered.lines;
        if lines.is_empty() {
            return;
        }
        let cls = |ch: char| -> u8 {
            if ch.is_whitespace() {
                0
            } else if big_word || ch.is_alphanumeric() || ch == '_' {
                1
            } else {
                2
            }
        };
        let mut l = self.cursor_line;
        let mut c = self.cursor_col + 1;

        let (target_l, mut target_c) = loop {
            let chars: Vec<char> = lines[l].plain_text.chars().collect();
            let mask = &lines[l].selectable_char_mask;
            while c < chars.len() {
                if mask.get(c).copied().unwrap_or(false) && !chars[c].is_whitespace() {
                    break;
                }
                c += 1;
            }
            if c < chars.len() {
                break (l, c);
            }
            if l + 1 >= lines.len() {
                return;
            }
            l += 1;
            c = 0;
        };

        let chars: Vec<char> = lines[target_l].plain_text.chars().collect();
        let mask = &lines[target_l].selectable_char_mask;
        let target_cls = cls(chars[target_c]);
        while target_c + 1 < chars.len()
            && mask.get(target_c + 1).copied().unwrap_or(false)
            && cls(chars[target_c + 1]) == target_cls
        {
            target_c += 1;
        }
        self.cursor_line = target_l;
        self.cursor_col = target_c;
        self.desired_col = target_c;
        self.auto_follow_h_offset();
        self.sync_comment_to_cursor();
    }

    pub fn find_char(&mut self, ch: char, forward: bool) -> bool {
        self.last_find = Some(ch);
        let Some(rl) = self.rendered.lines.get(self.cursor_line) else {
            return false;
        };
        let chars: Vec<char> = rl.plain_text.chars().collect();
        let mask = &rl.selectable_char_mask;
        if forward {
            for (i, &c) in chars.iter().enumerate().skip(self.cursor_col + 1) {
                if c == ch && mask.get(i).copied().unwrap_or(false) {
                    self.cursor_col = i;
                    self.desired_col = i;
                    self.auto_follow_h_offset();
                    return true;
                }
            }
        } else {
            for i in (0..self.cursor_col).rev() {
                if chars[i] == ch && mask.get(i).copied().unwrap_or(false) {
                    self.cursor_col = i;
                    self.desired_col = i;
                    self.auto_follow_h_offset();
                    return true;
                }
            }
        }
        false
    }

    pub fn jump_matching_bracket(&mut self) {
        let Some(rl) = self.rendered.lines.get(self.cursor_line) else {
            return;
        };
        let chars: Vec<char> = rl.plain_text.chars().collect();
        let mask = &rl.selectable_char_mask;
        let mut start_col = None;
        for (i, &c) in chars.iter().enumerate().skip(self.cursor_col) {
            if mask.get(i).copied().unwrap_or(false)
                && matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>')
            {
                start_col = Some((i, c));
                break;
            }
        }
        let Some((sc, open_ch)) = start_col else {
            return;
        };
        let (target_ch, forward) = match open_ch {
            '(' => (')', true),
            '[' => (']', true),
            '{' => ('}', true),
            '<' => ('>', true),
            ')' => ('(', false),
            ']' => ('[', false),
            '}' => ('{', false),
            '>' => ('<', false),
            _ => return,
        };
        let mut depth = 0i32;
        if forward {
            for li in self.cursor_line..self.rendered.lines.len() {
                let l_chars: Vec<char> = self.rendered.lines[li].plain_text.chars().collect();
                let l_mask = &self.rendered.lines[li].selectable_char_mask;
                let from = if li == self.cursor_line { sc } else { 0 };
                for (ci, &c) in l_chars.iter().enumerate().skip(from) {
                    if !l_mask.get(ci).copied().unwrap_or(false) {
                        continue;
                    }
                    if c == open_ch {
                        depth += 1;
                    } else if c == target_ch {
                        depth -= 1;
                        if depth == 0 {
                            self.cursor_line = li;
                            self.cursor_col = ci;
                            self.desired_col = ci;
                            self.auto_follow_h_offset();
                            return;
                        }
                    }
                }
            }
        } else {
            for li in (0..=self.cursor_line).rev() {
                let l_chars: Vec<char> = self.rendered.lines[li].plain_text.chars().collect();
                let l_mask = &self.rendered.lines[li].selectable_char_mask;
                let up_to = if li == self.cursor_line {
                    sc + 1
                } else {
                    l_chars.len()
                };
                for ci in (0..up_to.min(l_chars.len())).rev() {
                    if !l_mask.get(ci).copied().unwrap_or(false) {
                        continue;
                    }
                    let c = l_chars[ci];
                    if c == open_ch {
                        depth += 1;
                    } else if c == target_ch {
                        depth -= 1;
                        if depth == 0 {
                            self.cursor_line = li;
                            self.cursor_col = ci;
                            self.desired_col = ci;
                            self.auto_follow_h_offset();
                            return;
                        }
                    }
                }
            }
        }
    }

    pub fn swap_visual_ends(&mut self) {
        match self.visual {
            DocVisualMode::Char {
                anchor_line,
                anchor_col,
            } => {
                let prev_l = self.cursor_line;
                let prev_c = self.cursor_col;
                self.cursor_line = anchor_line;
                self.cursor_col = anchor_col;
                self.desired_col = anchor_col;
                self.visual = DocVisualMode::Char {
                    anchor_line: prev_l,
                    anchor_col: prev_c,
                };
            }
            DocVisualMode::Line { anchor_line } => {
                let prev_l = self.cursor_line;
                self.cursor_line = anchor_line;
                self.visual = DocVisualMode::Line {
                    anchor_line: prev_l,
                };
                self.clamp_cursor_to_selectable();
            }
            DocVisualMode::None => {}
        }
    }

    /// Cleanly extract Visual selection (rejoining wrapped lines of the same `source_para_id`,
    /// stripping UI chrome), or the active paragraph/line text in Normal mode.
    pub fn selected_or_line_text(&self) -> String {
        match self.visual {
            DocVisualMode::Line { anchor_line } => {
                let lo = anchor_line.min(self.cursor_line);
                let hi = anchor_line
                    .max(self.cursor_line)
                    .min(self.rendered.lines.len().saturating_sub(1));
                self.join_lines_by_paragraph((lo..=hi).map(|li| {
                    let rl = &self.rendered.lines[li];
                    (rl.source_para_id, rl.selectable_text())
                }))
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
                let max_li = l2.min(self.rendered.lines.len().saturating_sub(1));
                self.join_lines_by_paragraph((l1..=max_li).map(|li| {
                    let rl = &self.rendered.lines[li];
                    let chars: Vec<char> = rl.plain_text.chars().collect();
                    let start = if li == l1 { c1.min(chars.len()) } else { 0 };
                    let end = if li == l2 {
                        (c2 + 1).min(chars.len())
                    } else {
                        chars.len()
                    };
                    let mut seg = String::new();
                    let mut crossed_border = false;
                    for (i, &ch) in chars.iter().enumerate().take(end).skip(start) {
                        if rl.selectable_char_mask.get(i).copied().unwrap_or(false) {
                            if crossed_border && !seg.is_empty() && !seg.ends_with(' ') {
                                seg.push(' ');
                            }
                            crossed_border = false;
                            seg.push(ch);
                        } else if ch == '│' && !seg.is_empty() {
                            crossed_border = true;
                        }
                    }
                    (rl.source_para_id, seg)
                }))
            }
            DocVisualMode::None => self
                .rendered
                .lines
                .get(self.cursor_line)
                .map(|l| l.selectable_text().trim().to_string())
                .unwrap_or_default(),
        }
    }

    /// Full text of the cursor's source paragraph (used for Normal-mode `c` paragraph comment quote).
    pub fn cursor_paragraph_text(&self) -> String {
        let Some(cur) = self.rendered.lines.get(self.cursor_line) else {
            return String::new();
        };
        let pid = cur.source_para_id;
        if pid == 0 {
            return cur.selectable_text().trim().to_string();
        }
        self.rendered
            .lines
            .iter()
            .filter(|l| l.source_para_id == pid)
            .map(|l| l.selectable_text().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn join_lines_by_paragraph<I>(&self, items: I) -> String
    where
        I: IntoIterator<Item = (usize, String)>,
    {
        let mut out = String::new();
        let mut last_pid: Option<usize> = None;
        for (pid, text) in items {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !out.is_empty() {
                if pid != 0 && last_pid == Some(pid) {
                    out.push(' ');
                } else {
                    out.push('\n');
                }
            }
            out.push_str(trimmed);
            last_pid = Some(pid);
        }
        out
    }

    /// Sync live editor `(cursor_p, cursor_c)` from rendered `(cursor_line, cursor_col)` after
    /// passthrough `/` / `n` / `N` / `*` / `#` search jumps!
    pub fn sync_editor_cursor_from_rendered(&mut self) {
        let pos = self.rendered.lines.get(self.cursor_line).and_then(|rl| {
            rl.editor_pos_map
                .get(self.cursor_col)
                .copied()
                .flatten()
                .or_else(|| rl.editor_pos_map.iter().copied().flatten().next())
                .or_else(|| rl.empty_editor_slots.first().map(|&(_, ep)| (ep, 0)))
        });
        if let (Some(ed), Some((ep, ec))) = (&mut self.editor, pos) {
            ed.cursor_p = ep.min(ed.paragraphs.len().saturating_sub(1));
            ed.cursor_c = ec.min(ed.paragraphs[ed.cursor_p].char_len().saturating_sub(1));
            ed.desired_col = ed.cursor_c;
        }
    }

    /// Word under cursor for `*` / `#` whole-word search.
    pub fn word_under_cursor(&self) -> Option<String> {
        let rl = self.rendered.lines.get(self.cursor_line)?;
        let chars: Vec<char> = rl.plain_text.chars().collect();
        let mask = &rl.selectable_char_mask;
        if chars.is_empty() {
            return None;
        }
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut idx = self.cursor_col.min(chars.len() - 1);
        if !is_word(chars[idx]) || !mask.get(idx).copied().unwrap_or(false) {
            idx = chars
                .iter()
                .enumerate()
                .skip(idx)
                .find(|&(i, &c)| is_word(c) && mask.get(i).copied().unwrap_or(false))
                .map(|(i, _)| i)?;
        }
        let mut start = idx;
        while start > 0
            && is_word(chars[start - 1])
            && mask.get(start - 1).copied().unwrap_or(false)
        {
            start -= 1;
        }
        let mut end = idx + 1;
        while end < chars.len() && is_word(chars[end]) && mask.get(end).copied().unwrap_or(false) {
            end += 1;
        }
        Some(chars[start..end].iter().collect())
    }

    pub fn run_search(&mut self, query: &str, forward: bool, whole_word: bool) -> usize {
        let q = query.trim().to_string();
        if q.is_empty() {
            self.search_query = None;
            self.search_spans.clear();
            self.search_whole_word = false;
            return 0;
        }
        self.search_query = Some(q.clone());
        self.search_whole_word = whole_word;
        self.recompute_search_spans(&q);
        if !self.search_spans.is_empty() {
            if forward {
                self.search_match_idx = self
                    .search_spans
                    .iter()
                    .position(|&(l, c, _)| (l, c) >= (self.cursor_line, self.cursor_col))
                    .unwrap_or(0);
            } else {
                self.search_match_idx = self
                    .search_spans
                    .iter()
                    .rposition(|&(l, c, _)| (l, c) <= (self.cursor_line, self.cursor_col))
                    .unwrap_or(self.search_spans.len() - 1);
            }
            let (ml, mc, _) = self.search_spans[self.search_match_idx];
            self.cursor_line = ml;
            self.cursor_col = mc;
            self.desired_col = mc;
            self.auto_follow_h_offset();
        }
        self.search_spans.len()
    }

    fn recompute_search_spans(&mut self, query: &str) {
        self.search_spans.clear();
        let needle_chars: Vec<char> = query.to_lowercase().chars().collect();
        let nlen = needle_chars.len();
        if nlen == 0 {
            return;
        }
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        for (li, rl) in self.rendered.lines.iter().enumerate() {
            let chars: Vec<char> = rl.plain_text.chars().collect();
            let mask = &rl.selectable_char_mask;
            if chars.len() < nlen {
                continue;
            }
            let mut i = 0usize;
            while i + nlen <= chars.len() {
                let mut ok = true;
                for k in 0..nlen {
                    if !mask.get(i + k).copied().unwrap_or(false) {
                        ok = false;
                        break;
                    }
                    let lc = chars[i + k].to_lowercase().next().unwrap_or('\0');
                    if lc != needle_chars[k] {
                        ok = false;
                        break;
                    }
                }
                if ok && self.search_whole_word {
                    let left_ok = i == 0 || !is_word(chars[i - 1]);
                    let right_ok = i + nlen >= chars.len() || !is_word(chars[i + nlen]);
                    if !left_ok || !right_ok {
                        ok = false;
                    }
                }
                if ok {
                    self.search_spans.push((li, i, i + nlen));
                    i += nlen;
                } else {
                    i += 1;
                }
            }
        }
    }

    pub fn next_search_match(&mut self, forward: bool) {
        if self.search_spans.is_empty() {
            return;
        }
        if forward {
            self.search_match_idx = (self.search_match_idx + 1) % self.search_spans.len();
        } else {
            self.search_match_idx =
                (self.search_match_idx + self.search_spans.len() - 1) % self.search_spans.len();
        }
        let (ml, mc, _) = self.search_spans[self.search_match_idx];
        self.cursor_line = ml;
        self.cursor_col = mc;
        self.desired_col = mc;
        self.auto_follow_h_offset();
    }

    pub fn selected_comment(&self) -> Option<&DriveComment> {
        self.displayed_comments
            .get(self.comment_cursor)
            .map(|d| &d.comment)
    }

    /// Collect all links from the document AND comments, prioritizing links on the cursor line
    /// (or selected comment when Comments column is focused).
    pub fn all_links_prioritized(&self) -> Vec<LinkItem> {
        let mut priority = Vec::new();
        let mut rest = Vec::new();

        // 1. Prioritize links in selected comment (when Comments focused) or cursor line (when Doc focused)
        if self.pane_mode == DocPaneMode::CommentsSplit {
            if let Some(c) = self.selected_comment() {
                priority.extend(extract_comment_links(c));
            }
        } else if let Some(rl) = self.rendered.lines.get(self.cursor_line) {
            let line_txt = rl.selectable_text();
            priority.extend(dash_ui::modals::LinkPickerModal::extract_links(
                &line_txt,
                &[],
            ));
            if let Some(tab) = self.doc.tabs.get(self.active_tab) {
                for l in &tab.links {
                    if line_txt.contains(&l.label) || line_txt.contains(&l.url) {
                        priority.push(l.clone());
                    }
                }
            }
        }

        // 2. All tab links + all comment links
        if let Some(tab) = self.doc.tabs.get(self.active_tab) {
            rest.extend(tab.links.clone());
        }
        for c in &self.comments {
            if !c.deleted {
                rest.extend(extract_comment_links(c));
            }
        }

        // Deduplicate preserving priority first!
        let mut combined = priority;
        combined.extend(rest);
        dash_ui::modals::LinkPickerModal::extract_links(&self.full_plain_text(), &combined)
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

fn extract_comment_links(c: &DriveComment) -> Vec<LinkItem> {
    let mut text = c.content.clone();
    for r in &c.replies {
        if !r.deleted {
            text.push('\n');
            text.push_str(&r.content);
        }
    }
    dash_ui::modals::LinkPickerModal::extract_links(&text, &[])
}

/// Information returned to `App::draw` so virtual placements are transmitted once per image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleInlineImage {
    pub object_id: String,
    pub cols: u16,
    pub rows: u16,
}

/// Render the full frameless `DocPage` (2-line header + optional sticky error banner + sticky
/// breadcrumb + In-Place WYSIWYG body or Viewing body + 1-col divider + comments).
/// Returns `(visible_inline_images, optional_editor_hardware_cursor)`.
#[allow(clippy::too_many_arguments)]
pub fn render_doc_page(
    area: Rect,
    buf: &mut Buffer,
    state: &mut DocPageState,
    me: Option<&DriveUser>,
    loaded_images: &HashMap<String, LoadedDocImage>,
    cell_px: (u16, u16),
    blink_on: bool,
    spinner_tick: usize,
    now: DateTime<Utc>,
    hyperlinks: &mut HyperlinkRegistry,
    inline_composer: Option<&mut CommentComposerModal>,
    ai_sidebar: Option<AiSidebarContext<'_>>,
) -> (Vec<VisibleInlineImage>, Option<(u16, u16)>) {
    if area.height < 5 || area.width < 24 {
        return (Vec::new(), None);
    }

    let has_failed_banner = state.flush_state.has_failed();
    let has_edit_bar = state.editor.is_some();
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(if has_failed_banner { 1 } else { 0 }),
            Constraint::Min(1),
            Constraint::Length(if has_edit_bar { 1 } else { 0 }),
        ])
        .split(area);

    // Sticky Red Error Banner in BOTH Edit & Viewing modes when a flush batch failed!
    if let Some((batch, err)) = &state.flush_state.failed_batch {
        let banner_rect = v_chunks[1];
        let banner_st = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_RED)
            .add_modifier(Modifier::BOLD);
        for x in banner_rect.x..banner_rect.x + banner_rect.width {
            buf[(x, banner_rect.y)].set_symbol(" ").set_style(banner_st);
        }
        let unsaved = state
            .flush_state
            .unsaved_op_count(state.editor.as_ref().map(|e| e.dirty_op_count).unwrap_or(0));
        let right_actions = "  [C-↵] Retry  [C-x] Discard ";
        let max_err_w = usize::from(banner_rect.width)
            .saturating_sub(right_actions.len() + 30)
            .max(12);
        let err_short = truncate_str(err, max_err_w);
        let msg = format!(
            " \u{f071} Save failed ({} unsaved): {err_short}{right_actions}",
            unsaved.max(batch.op_count)
        );
        Paragraph::new(Line::from(Span::styled(msg, banner_st))).render(banner_rect, buf);
    }

    let show_sidebar = state.pane_mode != DocPaneMode::DocFullWidth && area.width >= 60;
    let main_area = v_chunks[2];

    // Dedicated 1-col full-height colored left gutter rail (`┃`) in Edit Mode!
    let edit_rail_color = state.editor.as_ref().map(|ed| {
        if state.flush_state.has_failed() {
            theme::MOCHA_RED
        } else if ed.dirty || state.flush_state.has_pending_work() {
            theme::MOCHA_YELLOW
        } else {
            match ed.mode {
                DocEditorMode::Insert => theme::MOCHA_GREEN,
                DocEditorMode::Normal => theme::MOCHA_PEACH,
                DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                    theme::MOCHA_BLUE
                }
            }
        }
    });

    let (body_area, divider_x, sidebar_area) = if show_sidebar {
        let max_left = (state.prose_width + 6).min(usize::from(main_area.width) * 68 / 100);
        let left_w = (max_left as u16).clamp(30, main_area.width.saturating_sub(26));
        let div_x = main_area.x + left_w;
        let sb_x = div_x + 1;
        let sb_w = main_area.width.saturating_sub(left_w + 1);
        (
            Rect::new(main_area.x, main_area.y, left_w, main_area.height),
            Some(div_x),
            Some(Rect::new(sb_x, main_area.y, sb_w, main_area.height)),
        )
    } else {
        (main_area, None, None)
    };

    // Reserve 1-col left rail when editing
    let inner_body = if edit_rail_color.is_some() && body_area.width > 6 {
        Rect::new(
            body_area.x + 1,
            body_area.y,
            body_area.width - 1,
            body_area.height,
        )
    } else {
        body_area
    };

    let target_prose_w = (usize::from(inner_body.width).saturating_sub(4))
        .min(state.prose_width)
        .max(24);
    state.ensure_rendered_with_images(target_prose_w, me, loaded_images, cell_px, hyperlinks);

    // Sticky breadcrumb shown ONLY on multi-screen docs (`line_count > view_h`)
    let raw_body_h = usize::from(inner_body.height);
    let show_sticky = state.rendered.lines.len() > raw_body_h && inner_body.height >= 4;
    let (sticky_rect, scroll_rect) = if show_sticky {
        let sticky_w = if show_sidebar {
            inner_body.width
        } else {
            (target_prose_w as u16 + 4).min(inner_body.width)
        };
        (
            Some(Rect::new(inner_body.x, inner_body.y, sticky_w, 1)),
            Rect::new(
                inner_body.x,
                inner_body.y + 1,
                inner_body.width,
                inner_body.height.saturating_sub(1),
            ),
        )
    } else {
        (None, inner_body)
    };

    let view_h = usize::from(scroll_rect.height);
    state.view_height = view_h;
    if let Some(ed) = &mut state.editor {
        ed.view_height = view_h.max(8);
    }
    if view_h > 0 {
        if state.cursor_line < state.scroll {
            state.scroll = state.cursor_line;
        } else if state.cursor_line >= state.scroll + view_h {
            state.scroll = state.cursor_line + 1 - view_h;
        }
    }

    render_doc_header(v_chunks[0], buf, state, spinner_tick, hyperlinks);

    // Draw 1-col full-height colored left gutter rail (`┃`) in Edit Mode!
    if let Some(rail_col) = edit_rail_color {
        let rail_st = Style::default()
            .fg(rail_col)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD);
        for y in body_area.y..body_area.y + body_area.height {
            buf[(body_area.x, y)].set_symbol("┃").set_style(rail_st);
        }
    }

    if let Some(sr) = sticky_rect {
        render_sticky_breadcrumb(sr, buf, state);
    }

    let (visible_images, editor_cursor) =
        render_doc_body(scroll_rect, buf, state, loaded_images, blink_on);

    // Clean 1-col `│` vertical divider (`BLUE` when Comments focused, `SURFACE1` otherwise)
    if let Some(dx) = divider_x {
        let div_color = if state.pane_mode == DocPaneMode::CommentsSplit {
            theme::MOCHA_BLUE
        } else {
            theme::MOCHA_SURFACE1
        };
        let div_style = Style::default().fg(div_color).bg(Color::Reset);
        for y in main_area.y..main_area.y + main_area.height {
            buf[(dx, y)].set_symbol("│").set_style(div_style);
        }
    }

    let mut inline_comment_cursor = None;
    if let Some(sb_rect) = sidebar_area {
        let cfg = state.comment_cfg;
        let selected_idx = state.comment_cursor;
        let focused = state.pane_mode == DocPaneMode::CommentsSplit && state.editor.is_none();
        let items = state.displayed_comments.clone();
        inline_comment_cursor = render_doc_comments_sidebar(
            sb_rect,
            buf,
            focused,
            &items,
            selected_idx,
            cfg,
            &mut state.comments_sidebar,
            now,
            inline_composer,
            ai_sidebar,
        );
    }

    if state.outline_modal.open {
        state.outline_modal.render(area, buf, state.active_tab);
    }

    // Colored bottom Edit Mode status bar: mode badge + pending operator/count pill!
    if let Some(ed) = &state.editor {
        let bar = v_chunks[3];
        if bar.height >= 1 && bar.width >= 10 {
            let mantle = Style::default().bg(theme::MOCHA_MANTLE);
            for x in bar.x..bar.x + bar.width {
                buf[(x, bar.y)].set_symbol(" ").set_style(mantle);
            }
            let badge_bg = match ed.mode {
                DocEditorMode::Insert => theme::MOCHA_GREEN,
                DocEditorMode::Normal => theme::MOCHA_PEACH,
                DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                    theme::MOCHA_BLUE
                }
            };
            let mut spans = vec![
                Span::styled(
                    format!(" {} ", ed.mode_badge()),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(badge_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ", mantle),
            ];
            let pending = ed.pending_label();
            if !pending.is_empty() {
                spans.push(Span::styled(
                    format!(" {pending} "),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(" ", mantle));
            }
            spans.push(Span::styled(
                format!(
                    "¶ {}/{} · C{}",
                    ed.cursor_p + 1,
                    ed.paragraphs.len().max(1),
                    ed.cursor_c + 1
                ),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT1)
                    .bg(theme::MOCHA_MANTLE),
            ));
            if let Some((_, _, r, c)) = ed.paragraphs.get(ed.cursor_p).and_then(|p| p.table_cell) {
                spans.push(Span::styled(
                    format!("  ·  Table R{}C{} ([t] menu)", r + 1, c + 1),
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .bg(theme::MOCHA_MANTLE),
                ));
            }
            buf.set_line(bar.x, bar.y, &Line::from(spans), bar.width);
        }
    }

    (visible_images, inline_comment_cursor.or(editor_cursor))
}

/// 2-Line Frameless Header:
/// - Line 1: star, doc icon, OSC 8 clickable title, `[M] Viewing` / `[M] Editing` pill, active
///   typing style pills (`B`/`I`/`</>`), unsaved/saving badge, and comment filter summary.
/// - Line 2: auto-windowed rounded tab pills + pinned right `[o] Tabs & Outline` / `[o] Outline (N)`
fn render_doc_header(
    area: Rect,
    buf: &mut Buffer,
    state: &DocPageState,
    spinner_tick: usize,
    hyperlinks: &mut HyperlinkRegistry,
) {
    let (tab_open, doc_open) = state.open_comment_counts();
    let title_tag = hyperlinks.register(state.file.web_url());

    let mut l1 = vec![Span::raw(" ")];
    if state.file.starred {
        l1.push(Span::styled(
            "\u{f005} ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }
    l1.push(Span::styled(
        "\u{f0219} ",
        Style::default().fg(theme::MOCHA_SAPPHIRE),
    ));
    l1.push(Span::styled(
        truncate_str(
            &state.file.name,
            usize::from(area.width).saturating_sub(62).max(14),
        ),
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            .underline_color(title_tag),
    ));
    l1.push(Span::raw("  "));

    // Rounded `[M] Viewing` / `[M] Editing` pill
    let (pill_txt, pill_bg) = if let Some(ed) = &state.editor {
        let bg = match ed.mode {
            DocEditorMode::Insert => theme::MOCHA_GREEN,
            DocEditorMode::Normal => theme::MOCHA_PEACH,
            DocEditorMode::VisualChar { .. } | DocEditorMode::VisualLine { .. } => {
                theme::MOCHA_BLUE
            }
        };
        ("[M] Editing", bg)
    } else {
        match state.visual {
            DocVisualMode::None => ("[M] Viewing", theme::MOCHA_BLUE),
            DocVisualMode::Char { .. } => ("VISUAL", theme::MOCHA_MAUVE),
            DocVisualMode::Line { .. } => ("V-LINE", theme::MOCHA_MAUVE),
        }
    };
    l1.push(Span::styled(PILL_LEFT, Style::default().fg(pill_bg)));
    l1.push(Span::styled(
        format!(" {pill_txt} "),
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(pill_bg)
            .add_modifier(Modifier::BOLD),
    ));
    l1.push(Span::styled(PILL_RIGHT, Style::default().fg(pill_bg)));

    // Active Insert typing style pills (`B`, `I`, `</>`) + unsaved/saving indicator!
    if let Some(ed) = &state.editor {
        if ed.is_insert_mode() {
            l1.push(Span::raw(" "));
            let style_pill = |lbl: &str, active: bool, col: Color| -> Span<'static> {
                if active {
                    Span::styled(
                        format!(" {lbl} "),
                        Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(col)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(
                        format!(" {lbl} "),
                        Style::default()
                            .fg(theme::MOCHA_OVERLAY1)
                            .bg(theme::MOCHA_SURFACE0),
                    )
                }
            };
            l1.push(style_pill("B", ed.active_style.bold, theme::MOCHA_PEACH));
            l1.push(Span::raw(" "));
            l1.push(style_pill("I", ed.active_style.italic, theme::MOCHA_MAUVE));
            l1.push(Span::raw(" "));
            l1.push(style_pill("</>", ed.active_style.code, theme::MOCHA_GREEN));
        }
        let unsaved = state.flush_state.unsaved_op_count(ed.dirty_op_count);
        if state.flush_state.is_saving() {
            const SPIN: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let ch = SPIN[spinner_tick % SPIN.len()];
            l1.push(Span::raw("  "));
            l1.push(Span::styled(
                format!("{ch} Saving..."),
                Style::default()
                    .fg(theme::MOCHA_TEAL)
                    .add_modifier(Modifier::BOLD),
            ));
        } else if unsaved > 0 && !state.flush_state.has_failed() {
            l1.push(Span::raw("  "));
            l1.push(Span::styled(
                format!("[● {unsaved} unsaved · C-↵]"),
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    } else if state.flush_state.is_saving() {
        const SPIN: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let ch = SPIN[spinner_tick % SPIN.len()];
        l1.push(Span::raw("  "));
        l1.push(Span::styled(
            format!("{ch} Saving..."),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    }

    l1.push(Span::raw("  "));

    let counts_txt = if state.doc.tabs.len() > 1 {
        format!(
            "[Tab] \u{f0e5} {tab_open}/{doc_open} ([C] {})",
            state.comment_cfg.summary_label()
        )
    } else {
        format!(
            "[Tab] \u{f0e5} {doc_open} ([C] {})",
            state.comment_cfg.summary_label()
        )
    };
    l1.push(Span::styled(counts_txt, theme::subtext_style()));

    if state.pending_find_char {
        l1.push(Span::raw(" "));
        l1.push(Span::styled(
            " f_ ",
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_PEACH)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(q) = &state.search_query {
        l1.push(Span::raw(" "));
        l1.push(Span::styled(
            format!(
                " /\"{q}\" ({}/{}) ",
                if state.search_spans.is_empty() {
                    0
                } else {
                    state.search_match_idx + 1
                },
                state.search_spans.len()
            ),
            Style::default()
                .fg(theme::MOCHA_CRUST)
                .bg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }

    Paragraph::new(Line::from(l1)).render(Rect::new(area.x, area.y, area.width, 1), buf);

    if area.height < 2 {
        return;
    }

    // Line 2: auto-windowed rounded tab pills + pinned right `[o] Tabs & Outline` / `[o] Outline (N)`
    let outline_count = state
        .doc
        .tabs
        .get(state.active_tab)
        .map(|t| t.outline.len())
        .unwrap_or(0);
    let right_hint = if state.doc.tabs.len() > 1 {
        format!("•  [o] Tabs & Outline ({outline_count}) ")
    } else {
        format!("•  [o] Outline ({outline_count}) ")
    };
    let right_w = right_hint.width() as u16;
    let avail_tabs_w = usize::from(area.width.saturating_sub(right_w + 2));

    let mut l2_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    if state.doc.tabs.len() > 1 {
        let total_tabs = state.doc.tabs.len();
        // Auto-window tabs centered around active_tab
        let mut start = state.active_tab;
        let mut end = state.active_tab;
        let tab_pill_width = |idx: usize| -> usize {
            let t = &state.doc.tabs[idx];
            let child = if t.nesting_level > 0 { 2 } else { 0 };
            let lbl_w = truncate_str(&t.title, 22).width();
            // pill caps(2) + `N: ` + child + lbl + gap(1)
            2 + format!("{}: ", idx + 1).len() + child + lbl_w + 1
        };
        let mut used = tab_pill_width(state.active_tab) + 12; // reserve space for overflow markers
        loop {
            let mut grew = false;
            if end + 1 < total_tabs {
                let w = tab_pill_width(end + 1);
                if used + w <= avail_tabs_w {
                    end += 1;
                    used += w;
                    grew = true;
                }
            }
            if start > 0 {
                let w = tab_pill_width(start - 1);
                if used + w <= avail_tabs_w {
                    start -= 1;
                    used += w;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }

        if start > 0 {
            l2_spans.push(Span::styled(format!("‹ +{start} "), theme::dim_style()));
        }
        for idx in start..=end {
            let t = &state.doc.tabs[idx];
            let active = idx == state.active_tab;
            let child_pfx = if t.nesting_level > 0 { "↳ " } else { "" };
            let label = format!("{child_pfx}{}: {}", idx + 1, truncate_str(&t.title, 22));
            let (bg, fg) = if active {
                (theme::MOCHA_BLUE, theme::MOCHA_CRUST)
            } else {
                (theme::MOCHA_SURFACE0, theme::MOCHA_SUBTEXT0)
            };
            l2_spans.push(Span::styled(PILL_LEFT, Style::default().fg(bg)));
            let mut st = Style::default().fg(fg).bg(bg);
            if active {
                st = st.add_modifier(Modifier::BOLD);
            }
            l2_spans.push(Span::styled(label, st));
            l2_spans.push(Span::styled(PILL_RIGHT, Style::default().fg(bg)));
            l2_spans.push(Span::raw(" "));
        }
        let hidden_right = total_tabs.saturating_sub(end + 1);
        if hidden_right > 0 {
            l2_spans.push(Span::styled(
                format!("+{hidden_right} ›"),
                theme::dim_style(),
            ));
        }
    } else {
        l2_spans.push(Span::styled(
            format!("Width: {} cols ([/])", state.prose_width),
            theme::dim_style(),
        ));
    }

    Paragraph::new(Line::from(l2_spans)).render(
        Rect::new(area.x, area.y + 1, area.width.saturating_sub(right_w), 1),
        buf,
    );
    if right_w < area.width {
        let rx = area.x + area.width.saturating_sub(right_w);
        Paragraph::new(Line::from(Span::styled(right_hint, theme::subtext_style())))
            .render(Rect::new(rx, area.y + 1, right_w, 1), buf);
    }
}

/// 1-row `MOCHA_MANTLE` Sticky Section Breadcrumb + Knob Progress Bar.
fn render_sticky_breadcrumb(area: Rect, buf: &mut Buffer, state: &DocPageState) {
    let mantle = Style::default().bg(theme::MOCHA_MANTLE);
    for x in area.x..area.x + area.width {
        buf[(x, area.y)].set_symbol(" ").set_style(mantle);
    }

    let total = state.rendered.lines.len().max(1);
    let cur = (state.cursor_line + 1).min(total);
    let pct = (cur * 100 / total).min(100);

    // Knob progress bar: `━━━━●─────  42% · cur/total `
    let bar_w = 10usize;
    let knob_pos = ((cur.saturating_sub(1) * bar_w) / total.max(1)).min(bar_w.saturating_sub(1));
    let meta = format!("  {pct:>3}% · {cur}/{total} ");
    let prog_total_w = bar_w + meta.width() + 1;

    let mut prog_spans = vec![Span::styled(" ", mantle)];
    if knob_pos > 0 {
        prog_spans.push(Span::styled(
            "━".repeat(knob_pos),
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(theme::MOCHA_MANTLE),
        ));
    }
    prog_spans.push(Span::styled(
        "●",
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(theme::MOCHA_MANTLE)
            .add_modifier(Modifier::BOLD),
    ));
    let rem = bar_w.saturating_sub(knob_pos + 1);
    if rem > 0 {
        prog_spans.push(Span::styled(
            "─".repeat(rem),
            Style::default()
                .fg(theme::MOCHA_SURFACE2)
                .bg(theme::MOCHA_MANTLE),
        ));
    }
    prog_spans.push(Span::styled(
        meta,
        Style::default()
            .fg(theme::MOCHA_SUBTEXT0)
            .bg(theme::MOCHA_MANTLE),
    ));

    // Left breadcrumb: `  § H1 › H2 › H3` (smart ancestor truncation + dedup against doc title)
    let raw_stack = state
        .rendered
        .lines
        .get(state.cursor_line)
        .map(|l| l.heading_stack.clone())
        .unwrap_or_default();
    let doc_title_lower = state.file.name.trim().to_ascii_lowercase();
    let dedup_stack: Vec<String> = raw_stack
        .into_iter()
        .enumerate()
        .filter(|(i, s)| !(*i == 0 && s.trim().to_ascii_lowercase() == doc_title_lower))
        .map(|(_, s)| s)
        .collect();

    let avail_left = usize::from(area.width).saturating_sub(prog_total_w + 4);
    let mut left_spans = vec![Span::styled(
        "  § ",
        Style::default()
            .fg(theme::MOCHA_MAUVE)
            .bg(theme::MOCHA_MANTLE)
            .add_modifier(Modifier::BOLD),
    )];

    if dedup_stack.is_empty() {
        left_spans.push(Span::styled(
            truncate_str(&state.file.name, avail_left),
            Style::default()
                .fg(theme::MOCHA_SUBTEXT0)
                .bg(theme::MOCHA_MANTLE),
        ));
    } else if dedup_stack.len() == 1 {
        left_spans.push(Span::styled(
            truncate_str(&dedup_stack[0], avail_left),
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(theme::MOCHA_MANTLE)
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        let leaf = dedup_stack.last().unwrap();
        let ancestors = &dedup_stack[..dedup_stack.len() - 1];
        let leaf_budget = (avail_left * 55 / 100).max(12).min(avail_left);
        let anc_budget = avail_left.saturating_sub(leaf_budget + 3);
        let per_anc = (anc_budget / ancestors.len().max(1)).max(6);
        for anc in ancestors {
            left_spans.push(Span::styled(
                truncate_str(anc, per_anc),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .bg(theme::MOCHA_MANTLE),
            ));
            left_spans.push(Span::styled(
                " › ",
                Style::default()
                    .fg(theme::MOCHA_OVERLAY0)
                    .bg(theme::MOCHA_MANTLE),
            ));
        }
        left_spans.push(Span::styled(
            truncate_str(leaf, leaf_budget),
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(theme::MOCHA_MANTLE)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let left_w = area.width.saturating_sub(prog_total_w as u16);
    buf.set_line(area.x, area.y, &Line::from(left_spans), left_w);
    if prog_total_w < usize::from(area.width) {
        let px = area.x + area.width.saturating_sub(prog_total_w as u16);
        buf.set_line(px, area.y, &Line::from(prog_spans), prog_total_w as u16);
    }
}

/// Render the frameless document body with character block cursor (Viewing) or real hardware
/// DECSCUSR/OSC12 cursor coordinates (In-Place WYSIWYG Editing), exact char-wise & multi-paragraph
/// Visual selection, armed-atomic highlight, inline search highlights, quote highlight, horizontal
/// pan, and Kitty Unicode image placeholders.
fn render_doc_body(
    area: Rect,
    buf: &mut Buffer,
    state: &DocPageState,
    loaded_images: &HashMap<String, LoadedDocImage>,
    blink_on: bool,
) -> (Vec<VisibleInlineImage>, Option<(u16, u16)>) {
    let mut visible_images: Vec<VisibleInlineImage> = Vec::new();
    let mut seen_img_ids: HashSet<String> = HashSet::new();
    let mut editor_hw_cursor: Option<(u16, u16)> = None;

    if area.height == 0 || area.width < 6 {
        return (visible_images, None);
    }

    let is_editing = state.editor.is_some();
    let editor_visual_bounds = state
        .editor
        .as_ref()
        .and_then(DocEditorState::visual_bounds);
    let armed_atomic = state.editor.as_ref().and_then(|e| e.armed_atomic_delete);
    let focused = is_editing || state.pane_mode != DocPaneMode::CommentsSplit;
    let view_h = usize::from(area.height);
    let start = state
        .scroll
        .min(state.rendered.lines.len().saturating_sub(1));
    let end = (start + view_h).min(state.rendered.lines.len());

    // Selected comment's quoted text for inline yellow highlight in doc body (supports wrapped quotes!)
    let mut selected_quote_ranges: HashMap<usize, (usize, usize)> = HashMap::new();
    if let (Some(q_raw), Some(al)) = (
        state
            .selected_comment()
            .and_then(|c| c.quoted_text())
            .map(|q| {
                q.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase()
            })
            .filter(|q| q.len() >= 2),
        state
            .displayed_comments
            .get(state.comment_cursor)
            .and_then(|d| d.anchor_order),
    ) {
        // Build a normalized multi-line window starting at `al` covering the full source paragraph
        // (or enough lines for arbitrarily long wrapped quotes without a 4-line cutoff!)
        let anchor_pid = state
            .rendered
            .lines
            .get(al)
            .map(|l| l.source_para_id)
            .unwrap_or(0);
        let mut win_end = (al + 1).min(state.rendered.lines.len());
        while win_end < state.rendered.lines.len() {
            let pid = state.rendered.lines[win_end].source_para_id;
            if (anchor_pid != 0 && pid == anchor_pid)
                || (win_end < al + 24 && (anchor_pid == 0 || pid != 0))
            {
                win_end += 1;
            } else {
                break;
            }
        }
        let mut norm_chars: Vec<char> = Vec::new();
        let mut char_map: Vec<(usize, usize)> = Vec::new();
        let mut prev_ws = true;
        for (li, rl) in state
            .rendered
            .lines
            .iter()
            .enumerate()
            .take(win_end)
            .skip(al)
        {
            if li > al && !norm_chars.is_empty() && !prev_ws {
                norm_chars.push(' ');
                char_map.push((li, 0));
                prev_ws = true;
            }
            for (ci, ch) in rl.plain_text.chars().enumerate() {
                let selectable = rl.selectable_char_mask.get(ci).copied().unwrap_or(false);
                if !selectable {
                    continue;
                }
                if ch.is_whitespace() {
                    if !prev_ws {
                        norm_chars.push(' ');
                        char_map.push((li, ci));
                        prev_ws = true;
                    }
                } else {
                    for lc in ch.to_lowercase() {
                        norm_chars.push(lc);
                        char_map.push((li, ci));
                    }
                    prev_ws = false;
                }
            }
        }
        let norm_str: String = norm_chars.iter().collect();
        if let Some(byte_pos) = norm_str.find(&q_raw) {
            let start_nc = norm_str[..byte_pos].chars().count();
            let end_nc = start_nc + q_raw.chars().count();
            for &(li, ci) in &char_map[start_nc..end_nc.min(char_map.len())] {
                selected_quote_ranges
                    .entry(li)
                    .and_modify(|(lo, hi)| {
                        *lo = (*lo).min(ci);
                        *hi = (*hi).max(ci + 1);
                    })
                    .or_insert((ci, ci + 1));
            }
        }
    }

    // Build per-line search match lookup: line_idx -> Vec<(start_col, end_col, is_current)>
    let mut line_search_matches: HashMap<usize, Vec<(usize, usize, bool)>> = HashMap::new();
    for (idx, &(ml, mc1, mc2)) in state.search_spans.iter().enumerate() {
        if ml >= start && ml < end {
            line_search_matches.entry(ml).or_default().push((
                mc1,
                mc2,
                idx == state.search_match_idx,
            ));
        }
    }

    // Visual bounds helper
    let visual_char_range = |line_idx: usize, line_len: usize| -> Option<(usize, usize)> {
        match state.visual {
            DocVisualMode::None => None,
            DocVisualMode::Line { anchor_line } => {
                let lo = anchor_line.min(state.cursor_line);
                let hi = anchor_line.max(state.cursor_line);
                if line_idx >= lo && line_idx <= hi {
                    Some((0, line_len))
                } else {
                    None
                }
            }
            DocVisualMode::Char {
                anchor_line,
                anchor_col,
            } => {
                let ((l1, c1), (l2, c2)) =
                    if (anchor_line, anchor_col) <= (state.cursor_line, state.cursor_col) {
                        (
                            (anchor_line, anchor_col),
                            (self_or(state.cursor_line), state.cursor_col),
                        )
                    } else {
                        (
                            (state.cursor_line, state.cursor_col),
                            (anchor_line, anchor_col),
                        )
                    };
                if line_idx < l1 || line_idx > l2 {
                    return None;
                }
                let s = if line_idx == l1 { c1 } else { 0 };
                let e = if line_idx == l2 {
                    (c2 + 1).min(line_len)
                } else {
                    line_len
                };
                (s < e).then_some((s, e))
            }
        }
    };

    let text_x = area.x + 2;
    let text_w = area.width.saturating_sub(2);

    for (row_offset, line_idx) in (start..end).enumerate() {
        let y = area.y + row_offset as u16;
        let rl = &state.rendered.lines[line_idx];
        let is_cursor_line = line_idx == state.cursor_line;
        let has_text = rl.has_selectable_text();

        // 2-col left gutter: ONLY show blinking `▶ ` on non-text / image rows!
        if is_cursor_line && !has_text {
            let gutter_sym = if blink_on || !focused { "▶ " } else { "  " };
            let g_color = if focused {
                theme::MOCHA_BLUE
            } else {
                theme::MOCHA_SAPPHIRE
            };
            buf.set_line(
                area.x,
                y,
                &Line::from(Span::styled(
                    gutter_sym,
                    Style::default().fg(g_color).add_modifier(Modifier::BOLD),
                )),
                2,
            );
        }

        // Inline Kitty Unicode placeholder row (clips smoothly row-by-row when partially scrolled!)
        if let (Some(obj_id), Some(img_row), Some(slot_cols), Some(slot_rows)) = (
            rl.image_object_id.as_deref(),
            rl.image_row_idx,
            rl.image_slot_cols,
            rl.image_slot_rows,
        ) {
            if kitty_images_enabled() {
                if let Some(loaded) = loaded_images.get(obj_id) {
                    if seen_img_ids.insert(obj_id.to_string()) {
                        visible_images.push(VisibleInlineImage {
                            object_id: obj_id.to_string(),
                            cols: slot_cols as u16,
                            rows: slot_rows as u16,
                        });
                    }
                    write_kitty_placeholder_row(
                        buf,
                        text_x,
                        y,
                        text_w,
                        loaded.kitty_id,
                        img_row,
                        slot_cols,
                    );
                    continue;
                }
            }
        }

        // Flatten spans into per-char `(char, Style)` so we can apply exact char-level cursor,
        // char-wise Visual selection, inline search match highlights, quote highlight, and h_offset!
        let mut flat: Vec<(char, Style)> = Vec::with_capacity(rl.plain_text.chars().count());
        for sp in &rl.line.spans {
            for ch in sp.content.chars() {
                flat.push((ch, sp.style));
            }
        }

        let line_len = flat.len();
        let vis_range = visual_char_range(line_idx, line_len);
        let search_ranges = line_search_matches.get(&line_idx);

        // Selected-comment quote char range (supports single-line & multi-line wrapped quotes)
        let quote_range = selected_quote_ranges.get(&line_idx).copied();

        let row_bg = if is_cursor_line && (has_text || is_editing) {
            theme::MOCHA_SURFACE0
        } else {
            Color::Reset
        };

        // Fill cursor row highlight across prose area
        if row_bg != Color::Reset {
            for x in text_x..text_x + text_w {
                buf[(x, y)].set_symbol(" ").set_bg(row_bg);
            }
        }

        let mut cur_x = text_x;
        let max_x = text_x + text_w;
        let mut col_skipped = 0usize;

        for (ci, (ch, base_st)) in flat.into_iter().enumerate() {
            let cw = ch.width().unwrap_or(1);
            if col_skipped < state.h_offset {
                col_skipped += cw;
                continue;
            }
            if cur_x + (cw as u16) > max_x {
                break;
            }

            if is_editing && is_cursor_line && ci == state.cursor_col {
                editor_hw_cursor = Some((cur_x, y));
            }

            let is_selectable = rl.selectable_char_mask.get(ci).copied().unwrap_or(false);
            let mut st = base_st;
            if row_bg != Color::Reset && st.bg.is_none() {
                st = st.bg(row_bg);
            }

            // Selected comment quote highlight (YELLOW/CRUST)
            if let Some((qs, qe)) = quote_range {
                if ci >= qs && ci < qe && is_selectable {
                    st = Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD);
                }
            }

            // Inline search match highlight (distinct current-match PEACH vs other-match YELLOW)
            if let Some(matches) = search_ranges {
                for &(ms, me, is_cur) in matches {
                    if ci >= ms && ci < me {
                        st = Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(if is_cur {
                                theme::MOCHA_PEACH
                            } else {
                                theme::MOCHA_YELLOW
                            })
                            .add_modifier(Modifier::BOLD);
                        break;
                    }
                }
            }

            // Viewing Visual selection highlight (only selectable chars!)
            if !is_editing {
                if let Some((vs, ve)) = vis_range {
                    if ci >= vs && ci < ve && is_selectable {
                        st = st.bg(SELECTION_TINT_BG);
                    }
                }
            } else if let Some((ep, ec)) = rl.editor_pos_map.get(ci).copied().flatten() {
                // Live In-Place Edit Mode multi-paragraph VisualChar & VisualLine highlight!
                if let Some(((sp, sc), (ep_end, ec_end))) = editor_visual_bounds {
                    let in_vis = if sp == ep_end {
                        ep == sp && ec >= sc && ec < ec_end
                    } else if ep == sp {
                        ec >= sc
                    } else if ep == ep_end {
                        ec < ec_end
                    } else {
                        ep > sp && ep < ep_end
                    };
                    if in_vis {
                        st = st.bg(SELECTION_TINT_BG);
                    }
                }
                // Armed 2-step atomic delete highlight (RED/CRUST bold)!
                if armed_atomic == Some((ep, ec)) {
                    st = Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_RED)
                        .add_modifier(Modifier::BOLD);
                }
            }

            // Viewing character block cursor (in Edit Mode we use the real DECSCUSR + OSC12 cursor!)
            if !is_editing
                && is_cursor_line
                && has_text
                && ci == state.cursor_col
                && (blink_on || !focused)
            {
                let cur_bg = if focused {
                    theme::MOCHA_BLUE
                } else {
                    theme::MOCHA_SAPPHIRE
                };
                st = Style::default()
                    .fg(theme::MOCHA_CRUST)
                    .bg(cur_bg)
                    .add_modifier(Modifier::BOLD);
            }

            // Combining mark (`cw == 0`): append to the previous cell instead of overwriting cur_x!
            // If immediately following a wide char (`cw == 2`), step past its skipped trailing cell!
            if cw == 0 {
                if cur_x > text_x {
                    let mut prev_x = cur_x - 1;
                    if prev_x > text_x && buf[(prev_x, y)].skip {
                        prev_x -= 1;
                    }
                    let mut combined = buf[(prev_x, y)].symbol().to_string();
                    combined.push(ch);
                    buf[(prev_x, y)].set_symbol(&combined);
                }
                continue;
            }

            let mut s = [0u8; 4];
            let sym = ch.encode_utf8(&mut s);
            buf[(cur_x, y)].set_symbol(sym).set_style(st);
            // Wide character (`cw == 2`): mark trailing half-cell skipped so prefilled `" "`
            // on the cursor row never overwrites its right half!
            if cw == 2 && cur_x + 1 < max_x {
                buf[(cur_x + 1, y)]
                    .set_symbol("")
                    .set_style(st)
                    .set_skip(true);
            }
            cur_x += cw as u16;
        }

        // Handle Edit Mode cursor at EOL or on an empty editable paragraph / empty table cell!
        if is_editing && is_cursor_line && editor_hw_cursor.is_none() {
            let cx = cur_x.min(max_x.saturating_sub(1));
            editor_hw_cursor = Some((cx, y));
        }
    }

    (visible_images, editor_hw_cursor)
}

fn self_or(v: usize) -> usize {
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::ast::ParsedDocument;
    use crate::model::doc::GoogleDocument;
    use crate::model::{DriveCapabilities, FileKind, MIME_GOOGLE_DOC};

    fn sample_doc_state() -> DocPageState {
        let json = r#"{
          "documentId": "doc-vim",
          "title": "Vim Test",
          "body": {
            "content": [
              { "startIndex": 1, "endIndex": 12, "paragraph": { "paragraphStyle": { "namedStyleType": "HEADING_1" }, "elements": [{ "textRun": { "content": "Section One\n" } }] } },
              { "startIndex": 12, "endIndex": 60, "paragraph": { "elements": [{ "textRun": { "content": "alpha (beta [gamma]) delta epsilon\n" } }] } },
              { "startIndex": 60, "endIndex": 90, "paragraph": { "elements": [{ "textRun": { "content": "second paragraph word\n" } }] } }
            ]
          }
        }"#;
        let doc: GoogleDocument = serde_json::from_str(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&doc);
        let file = DriveFile {
            id: "doc-vim".into(),
            name: "Vim Test".into(),
            mime_type: MIME_GOOGLE_DOC.into(),
            kind: FileKind::Doc,
            modified_time: None,
            viewed_by_me_time: None,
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
        };
        DocPageState::new(file, parsed, vec![], true, 0)
    }

    #[test]
    fn vim_motions_word_bracket_find_and_char_visual_yank() {
        let mut st = sample_doc_state();
        // Move to paragraph containing `alpha (beta [gamma]) delta epsilon`
        let para_line = st
            .rendered
            .lines
            .iter()
            .position(|l| l.plain_text.contains("alpha (beta"))
            .unwrap();
        st.cursor_line = para_line;
        st.move_line_start_zero();
        assert_eq!(st.cursor_col, 0);

        // `f(` then `%` jumps to matching `)`
        assert!(st.find_char('(', true));
        assert_eq!(
            st.rendered.lines[para_line]
                .plain_text
                .chars()
                .nth(st.cursor_col),
            Some('(')
        );
        st.jump_matching_bracket();
        assert_eq!(
            st.rendered.lines[para_line]
                .plain_text
                .chars()
                .nth(st.cursor_col),
            Some(')')
        );

        // `w` moves to `delta`, `e` moves to end of `epsilon`, `b` moves back to start of `epsilon`
        st.move_word_forward(false);
        assert_eq!(st.word_under_cursor().as_deref(), Some("delta"));

        // Char-wise Visual selection selects ONLY exact substring
        st.move_line_start_zero();
        st.visual = DocVisualMode::Char {
            anchor_line: para_line,
            anchor_col: 0,
        };
        st.cursor_col = 4; // "alpha"
        assert_eq!(st.selected_or_line_text(), "alpha");
    }

    #[test]
    fn whole_word_search_highlights_exact_spans() {
        let mut st = sample_doc_state();
        let count = st.run_search("beta", true, true);
        assert_eq!(count, 1);
        let (ml, mc1, mc2) = st.search_spans[0];
        let matched: String = st.rendered.lines[ml]
            .plain_text
            .chars()
            .skip(mc1)
            .take(mc2 - mc1)
            .collect();
        assert_eq!(matched, "beta");

        // Partial word must NOT match when whole_word=true
        assert_eq!(st.run_search("bet", true, true), 0);
        // Partial word DOES match when whole_word=false
        assert_eq!(st.run_search("bet", true, false), 1);
    }
}
