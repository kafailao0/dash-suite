//! Top tab bar, single-column rounded card stream, in-place Vi editing,
//! and context-sensitive 2-row footer hint predicate for `keep-dash`.

use std::collections::HashSet;
use std::sync::OnceLock;

use chrono::Local;
use dash_ui::footer::KeyHint;
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use dash_ui::vi_input::{ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Widget};
use regex::Regex;
use unicode_width::UnicodeWidthStr;

use crate::model::{Note, NoteColor, NoteKind, NoteTab};
use crate::ui::{format_smart_timestamp, truncate_width, wrap_text_line};

// ---------------------------------------------------------------------------
// Stream Focus Stops
// ---------------------------------------------------------------------------

/// A navigable stop in the single-column card stream.
///
/// For folded notes, plain text notes, or checklists with no visible items,
/// `item_id` is `None`. For unfolded checklists with visible items, each visible
/// checklist item is a stop so `j/k` steps directly through items while `J/K`
/// jumps between notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamStop {
    pub note_id: String,
    pub item_id: Option<String>,
}

/// Build the ordered list of navigable stops for the visible notes.
pub fn build_stream_stops(
    notes: &[&Note],
    folded_ids: &HashSet<String>,
    hide_completed: bool,
) -> Vec<StreamStop> {
    let mut stops = Vec::new();
    for note in notes {
        let folded = folded_ids.contains(&note.id);
        if folded || note.kind == NoteKind::Note {
            stops.push(StreamStop {
                note_id: note.id.clone(),
                item_id: None,
            });
        } else {
            let visible_items: Vec<&str> = note
                .items
                .iter()
                .filter(|it| !hide_completed || !it.checked)
                .map(|it| it.id.as_str())
                .collect();
            if visible_items.is_empty() {
                stops.push(StreamStop {
                    note_id: note.id.clone(),
                    item_id: None,
                });
            } else {
                for item_id in visible_items {
                    stops.push(StreamStop {
                        note_id: note.id.clone(),
                        item_id: Some(item_id.to_string()),
                    });
                }
            }
        }
    }
    stops
}

// ---------------------------------------------------------------------------
// In-Place Vi Edit State
// ---------------------------------------------------------------------------

/// Active field while creating a new note in place at the top of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewNoteField {
    Title,
    Content,
}

/// Active in-place Vi editing session inside the card stream.
#[derive(Debug, Clone)]
pub enum InlineEdit {
    NoteTitle {
        note_id: String,
        original: String,
        input: ViInput,
    },
    NoteBody {
        note_id: String,
        original: String,
        input: ViInput,
    },
    ChecklistItem {
        note_id: String,
        item_id: String,
        original: String,
        input: ViInput,
    },
    NewChecklistItem {
        note_id: String,
        insert_index: usize,
        input: ViInput,
    },
    NewNote {
        kind: NoteKind,
        field: NewNoteField,
        title_input: ViInput,
        content_input: ViInput,
    },
}

impl InlineEdit {
    pub fn note_id(&self) -> Option<&str> {
        match self {
            Self::NoteTitle { note_id, .. }
            | Self::NoteBody { note_id, .. }
            | Self::ChecklistItem { note_id, .. }
            | Self::NewChecklistItem { note_id, .. } => Some(note_id.as_str()),
            Self::NewNote { .. } => None,
        }
    }

    pub fn active_input(&self) -> &ViInput {
        match self {
            Self::NoteTitle { input, .. }
            | Self::NoteBody { input, .. }
            | Self::ChecklistItem { input, .. }
            | Self::NewChecklistItem { input, .. } => input,
            Self::NewNote {
                field: NewNoteField::Title,
                title_input,
                ..
            } => title_input,
            Self::NewNote {
                field: NewNoteField::Content,
                content_input,
                ..
            } => content_input,
        }
    }

    pub fn active_input_mut(&mut self) -> &mut ViInput {
        match self {
            Self::NoteTitle { input, .. }
            | Self::NoteBody { input, .. }
            | Self::ChecklistItem { input, .. }
            | Self::NewChecklistItem { input, .. } => input,
            Self::NewNote {
                field: NewNoteField::Title,
                title_input,
                ..
            } => title_input,
            Self::NewNote {
                field: NewNoteField::Content,
                content_input,
                ..
            } => content_input,
        }
    }

    pub fn active_vi_mode(&self) -> ViMode {
        self.active_input().mode()
    }

    pub fn is_dirty(&self) -> bool {
        match self {
            Self::NoteTitle {
                original, input, ..
            }
            | Self::NoteBody {
                original, input, ..
            }
            | Self::ChecklistItem {
                original, input, ..
            } => input.text() != *original,
            Self::NewChecklistItem { input, .. } => !input.text().trim().is_empty(),
            Self::NewNote {
                title_input,
                content_input,
                ..
            } => !title_input.text().trim().is_empty() || !content_input.text().trim().is_empty(),
        }
    }

    pub fn edit_hint_kind(&self) -> EditHintKind {
        match self {
            Self::NoteTitle { .. } | Self::ChecklistItem { .. } => EditHintKind::SingleLine,
            Self::NoteBody { .. } => EditHintKind::MultiLine,
            Self::NewChecklistItem { .. } => EditHintKind::NewChecklistItem,
            Self::NewNote {
                field: NewNoteField::Title,
                ..
            } => EditHintKind::NewNoteTitle,
            Self::NewNote {
                kind: NoteKind::Note,
                field: NewNoteField::Content,
                ..
            } => EditHintKind::NewNoteBody,
            Self::NewNote {
                kind: NoteKind::Checklist,
                field: NewNoteField::Content,
                ..
            } => EditHintKind::NewChecklistItem,
        }
    }
}

// ---------------------------------------------------------------------------
// Stream View State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StreamViewState {
    pub cursor: usize,
    pub scroll_y: usize,
    pub last_viewport_height: usize,
    pub local_filter_active: bool,
    pub local_filter_input: ViInput,
    pub local_filter_query: String,
    pub backend_search_query: Option<String>,
    pub backend_search_notes: Vec<Note>,
    pub inline_edit: Option<InlineEdit>,
}

impl Default for StreamViewState {
    fn default() -> Self {
        Self {
            cursor: 0,
            scroll_y: 0,
            last_viewport_height: 20,
            local_filter_active: false,
            local_filter_input: ViInput::single_line()
                .with_placeholder("Filter title, body, checklist items, labels..."),
            local_filter_query: String::new(),
            backend_search_query: None,
            backend_search_notes: Vec::new(),
            inline_edit: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamic Footer Predicate
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditHintKind {
    SingleLine,
    MultiLine,
    NewNoteTitle,
    NewNoteBody,
    NewChecklistItem,
    LocalFilter,
}

/// Pure input snapshot describing the current UI context for building valid footer hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FooterHintContext {
    pub tab: NoteTab,
    pub is_authenticated: bool,
    pub has_notes: bool,
    pub focused_kind: Option<NoteKind>,
    pub focused_is_folded: bool,
    pub focused_has_item: bool,
    pub focused_can_reorder: bool,
    pub focused_has_completed: bool,
    pub focused_is_pinned: bool,
    pub focused_is_archived: bool,
    pub hide_completed: bool,
    pub can_undo: bool,
    pub has_active_filter_or_search: bool,
    pub editing_mode: Option<EditHintKind>,
}

/// Pure predicate helper producing ONLY bindings valid in the current UI context.
///
/// Never emits no-op keybindings (e.g., checklist bindings on a plain note, edit/archive
/// bindings in Trash, or note actions when the stream is empty).
pub fn build_footer_hints(ctx: FooterHintContext) -> Vec<KeyHint> {
    if let Some(edit_kind) = ctx.editing_mode {
        return match edit_kind {
            EditHintKind::SingleLine | EditHintKind::NewChecklistItem => vec![
                KeyHint::enabled("Enter", "Save"),
                KeyHint::enabled("Ctrl-s", "Save"),
                KeyHint::enabled("Esc", "Normal/Cancel"),
            ],
            EditHintKind::MultiLine => vec![
                KeyHint::enabled("Ctrl-s", "Save"),
                KeyHint::enabled("Esc", "Normal/Cancel"),
            ],
            EditHintKind::NewNoteTitle => vec![
                KeyHint::enabled("Enter/Tab", "Content"),
                KeyHint::enabled("Ctrl-s", "Save"),
                KeyHint::enabled("Esc", "Normal/Cancel"),
            ],
            EditHintKind::NewNoteBody => vec![
                KeyHint::enabled("Ctrl-s", "Save"),
                KeyHint::enabled("S-Tab", "Title"),
                KeyHint::enabled("Esc", "Normal/Cancel"),
            ],
            EditHintKind::LocalFilter => vec![
                KeyHint::enabled("Enter", "Apply"),
                KeyHint::enabled("Esc", "Clear"),
            ],
        };
    }

    let mut hints = Vec::new();

    if !ctx.is_authenticated {
        hints.push(KeyHint::enabled("L", "Login"));
    }

    if !ctx.has_notes {
        if ctx.tab != NoteTab::Trash {
            hints.push(KeyHint::enabled("n", "New note"));
            hints.push(KeyHint::enabled("N", "New list"));
        }
        if ctx.can_undo {
            hints.push(KeyHint::enabled("u", "Undo"));
        }
        if ctx.has_active_filter_or_search {
            hints.push(KeyHint::enabled("Esc", "Clear"));
        }
        hints.push(KeyHint::enabled("f", "Color"));
        hints.push(KeyHint::enabled("/", "Filter"));
        hints.push(KeyHint::enabled("S", "Search"));
        hints.push(KeyHint::enabled("R", "Sync"));
        return hints;
    }

    if ctx.tab == NoteTab::Trash {
        hints.push(KeyHint::enabled("j/k", "Move"));
        hints.push(KeyHint::enabled("u", "Restore"));
        hints.push(KeyHint::enabled("D", "Delete forever"));
        hints.push(KeyHint::enabled(
            "z",
            if ctx.focused_is_folded {
                "Unfold"
            } else {
                "Fold"
            },
        ));
        hints.push(KeyHint::enabled("Y", "Copy"));
        if ctx.has_active_filter_or_search {
            hints.push(KeyHint::enabled("Esc", "Clear"));
        }
        hints.push(KeyHint::enabled("/", "Filter"));
        hints.push(KeyHint::enabled("S", "Search"));
        return hints;
    }

    // Active browse mode (All / Pinned / Lists / Archive) with a focused note
    hints.push(KeyHint::enabled("j/k", "Move"));

    match ctx.focused_kind {
        Some(NoteKind::Checklist) => {
            if !ctx.focused_is_folded && ctx.focused_has_item {
                hints.push(KeyHint::enabled("Space", "Toggle"));
                hints.push(KeyHint::enabled("e", "Edit"));
                hints.push(KeyHint::enabled("o", "Add"));
                hints.push(KeyHint::enabled("d", "Remove"));
                if ctx.focused_can_reorder {
                    hints.push(KeyHint::enabled("[/]", "Reorder"));
                }
            } else {
                hints.push(KeyHint::enabled("o", "Add item"));
            }
            if ctx.focused_has_completed {
                hints.push(KeyHint::enabled(
                    "H",
                    if ctx.hide_completed {
                        "Show done"
                    } else {
                        "Hide done"
                    },
                ));
            }
        }
        Some(NoteKind::Note) => {
            hints.push(KeyHint::enabled("e", "Edit"));
            hints.push(KeyHint::enabled("t", "Title"));
        }
        None => {}
    }

    if ctx.focused_kind == Some(NoteKind::Checklist) {
        hints.push(KeyHint::enabled("t", "Title"));
    }
    hints.push(KeyHint::enabled("v", "$EDITOR"));
    hints.push(KeyHint::enabled(
        "p",
        if ctx.focused_is_pinned {
            "Unpin"
        } else {
            "Pin"
        },
    ));
    hints.push(KeyHint::enabled("c", "Color"));
    hints.push(KeyHint::enabled(
        "a",
        if ctx.focused_is_archived {
            "Unarchive"
        } else {
            "Archive"
        },
    ));
    hints.push(KeyHint::enabled("D", "Trash"));
    hints.push(KeyHint::enabled(
        "z",
        if ctx.focused_is_folded {
            "Unfold"
        } else {
            "Fold"
        },
    ));
    hints.push(KeyHint::enabled("O", "Links"));
    hints.push(KeyHint::enabled("y/Y", "Copy"));
    hints.push(KeyHint::enabled("n/N", "New"));
    if ctx.can_undo {
        hints.push(KeyHint::enabled("u", "Undo"));
    }
    if ctx.has_active_filter_or_search {
        hints.push(KeyHint::enabled("Esc", "Clear"));
    }
    hints.push(KeyHint::enabled("/", "Filter"));
    hints.push(KeyHint::enabled("S", "Search"));

    hints
}

// ---------------------------------------------------------------------------
// Stream Render Context & Rendering
// ---------------------------------------------------------------------------

pub struct StreamRenderContext<'a> {
    pub active_tab: NoteTab,
    pub color_filter: Option<NoteColor>,
    pub hide_completed: bool,
    pub folded_ids: &'a HashSet<String>,
    pub visible_notes: &'a [&'a Note],
    pub stops: &'a [StreamStop],
    pub syncing: bool,
    pub state: &'a mut StreamViewState,
    pub hyperlinks: &'a mut HyperlinkRegistry,
}

/// Render the top tab bar, optional inline local filter bar, and single-column card stream.
///
/// Returns the terminal screen cursor position `(x, y)` if an inline `ViInput` is focused.
pub fn render_stream(
    area: Rect,
    buf: &mut Buffer,
    ctx: &mut StreamRenderContext<'_>,
) -> Option<(u16, u16)> {
    if area.width < 12 || area.height < 3 {
        return None;
    }

    // Clear stream region with transparent Color::Reset background
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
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

    render_top_bar(
        chunks[0],
        buf,
        ctx.active_tab,
        ctx.color_filter,
        ctx.visible_notes.len(),
        ctx.syncing,
        &ctx.state.local_filter_query,
        ctx.state.backend_search_query.as_deref(),
    );

    let mut cursor_pos: Option<(u16, u16)> = None;

    if ctx.state.local_filter_active && chunks[1].height == 1 {
        cursor_pos = render_local_filter_bar(chunks[1], buf, &mut ctx.state.local_filter_input);
    }

    let stream_area = chunks[2];
    ctx.state.last_viewport_height = usize::from(stream_area.height);

    let card_cursor = render_card_stream(stream_area, buf, ctx);
    if cursor_pos.is_none() {
        cursor_pos = card_cursor;
    }

    cursor_pos
}

#[allow(clippy::too_many_arguments)]
fn render_top_bar(
    area: Rect,
    buf: &mut Buffer,
    active_tab: NoteTab,
    color_filter: Option<NoteColor>,
    visible_count: usize,
    syncing: bool,
    local_filter: &str,
    backend_search: Option<&str>,
) {
    let mut left_spans: Vec<Span<'static>> = Vec::new();
    for (idx, &tab) in NoteTab::all().iter().enumerate() {
        let num = idx + 1;
        let text = format!(" {num} {} ", tab.label());
        let style = if tab == active_tab {
            theme::active_tab_style()
        } else {
            theme::inactive_tab_style()
        };
        left_spans.push(Span::styled(text, style));
        left_spans.push(Span::styled(" ", theme::base_style()));
    }

    if let Some(color) = color_filter {
        left_spans.push(Span::styled(" ", theme::base_style()));
        left_spans.push(Span::styled(
            "● ",
            Style::default()
                .fg(color.mocha_rgb())
                .bg(theme::TINT_ACTIVE_TAB_BG)
                .add_modifier(Modifier::BOLD),
        ));
        left_spans.push(Span::styled(
            format!("{} ", color.label()),
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(theme::TINT_ACTIVE_TAB_BG),
        ));
    }

    let left_line = Line::from(left_spans);
    let left_w = left_line.width();
    buf.set_line(area.x, area.y, &left_line, area.width);

    // Right-aligned search / filter / sync status pill
    let status_pill = if let Some(q) = backend_search {
        Some((
            format!(" Search: \"{}\" ", truncate_width(q, 22)),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(theme::TINT_HIGHLIGHT_BG)
                .add_modifier(Modifier::BOLD),
        ))
    } else if !local_filter.is_empty() {
        Some((
            format!(" Filter: \"{}\" ", truncate_width(local_filter, 20)),
            Style::default()
                .fg(theme::MOCHA_SKY)
                .bg(theme::TINT_ACTIVE_TAB_BG),
        ))
    } else if syncing {
        Some((
            " Syncing... ".to_string(),
            Style::default().fg(theme::MOCHA_SKY).bg(Color::Reset),
        ))
    } else {
        Some((
            format!(" {visible_count} notes "),
            Style::default().fg(theme::MOCHA_OVERLAY1).bg(Color::Reset),
        ))
    };

    if let Some((text, style)) = status_pill {
        let w = text.width();
        let avail = usize::from(area.width);
        if w > 0 && avail > left_w + w + 1 {
            let start_x = area.x + area.width.saturating_sub(w as u16);
            let line = Line::from(Span::styled(text, style));
            buf.set_line(start_x, area.y, &line, w as u16);
        }
    }
}

fn render_local_filter_bar(
    area: Rect,
    buf: &mut Buffer,
    input: &mut ViInput,
) -> Option<(u16, u16)> {
    let prefix = " / ";
    buf.set_line(
        area.x,
        area.y,
        &Line::from(Span::styled(
            prefix,
            Style::default()
                .fg(theme::MOCHA_PEACH)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        )),
        area.width,
    );
    let pw = prefix.width() as u16;
    if area.width <= pw {
        return None;
    }
    let field_area = Rect::new(area.x + pw, area.y, area.width - pw, 1);
    input.render(field_area, buf, true)
}

fn render_card_stream(
    area: Rect,
    buf: &mut Buffer,
    ctx: &mut StreamRenderContext<'_>,
) -> Option<(u16, u16)> {
    if area.width < 10 || area.height == 0 {
        return None;
    }

    let has_new_note = matches!(ctx.state.inline_edit, Some(InlineEdit::NewNote { .. }));
    if ctx.visible_notes.is_empty() && !has_new_note {
        render_empty_stream(
            area,
            buf,
            ctx.active_tab,
            ctx.color_filter,
            !ctx.state.local_filter_query.is_empty() || ctx.state.backend_search_query.is_some(),
        );
        return None;
    }

    let card_width = area.width;
    let inner_width = usize::from(card_width.saturating_sub(2)).max(1);
    let now = Local::now();

    let focused_stop = ctx.stops.get(ctx.state.cursor).cloned();
    let focused_note_id = if has_new_note {
        None
    } else {
        focused_stop.as_ref().map(|s| s.note_id.as_str())
    };
    let focused_item_id = if has_new_note {
        None
    } else {
        focused_stop.as_ref().and_then(|s| s.item_id.as_deref())
    };

    // Pass 1: Measure heights and locate the focused range in virtual coordinates.
    struct MeasuredCard {
        height: usize,
        virtual_y: usize,
        /// Optional focused row span `(rel_start, rel_end)` inside this card.
        focus_span: Option<(usize, usize)>,
    }

    let mut total_y = 0usize;
    let mut new_note_measure: Option<MeasuredCard> = None;
    if let Some(InlineEdit::NewNote {
        kind,
        field,
        content_input,
        ..
    }) = ctx.state.inline_edit.as_ref()
    {
        let content_rows = match kind {
            NoteKind::Note => content_input.wrap_lines(inner_width).len().clamp(3, 10),
            NoteKind::Checklist => 1,
        };
        // Border top (1) + title row (1) + separator/label (1) + content rows + border bottom (1)
        let h = 2 + 2 + content_rows;
        let focus_row = match field {
            NewNoteField::Title => (0, 3.min(h)),
            NewNoteField::Content => (0, h),
        };
        new_note_measure = Some(MeasuredCard {
            height: h,
            virtual_y: total_y,
            focus_span: Some(focus_row),
        });
        total_y += h;
    }

    let mut note_measures: Vec<MeasuredCard> = Vec::with_capacity(ctx.visible_notes.len());
    for note in ctx.visible_notes {
        let is_focused = focused_note_id == Some(note.id.as_str());
        let active_edit_on_note = ctx
            .state
            .inline_edit
            .as_ref()
            .filter(|e| e.note_id() == Some(note.id.as_str()));
        let is_folded = ctx.folded_ids.contains(&note.id) && active_edit_on_note.is_none();

        let (height, focus_span) = measure_note_card(
            note,
            inner_width,
            is_folded,
            ctx.hide_completed,
            is_focused,
            focused_item_id,
            active_edit_on_note,
        );
        note_measures.push(MeasuredCard {
            height,
            virtual_y: total_y,
            focus_span,
        });
        total_y += height;
    }

    // Update scroll_y so the focused card/item stays inside the viewport.
    let viewport_h = usize::from(area.height);
    let focus_range = new_note_measure
        .as_ref()
        .and_then(|m| {
            m.focus_span
                .map(|(a, b)| (m.virtual_y + a, m.virtual_y + b))
        })
        .or_else(|| {
            note_measures.iter().find_map(|m| {
                m.focus_span
                    .map(|(a, b)| (m.virtual_y + a, m.virtual_y + b))
            })
        });

    if let Some((f_start, f_end)) = focus_range {
        if f_start < ctx.state.scroll_y {
            ctx.state.scroll_y = f_start;
        } else if f_end > ctx.state.scroll_y + viewport_h {
            ctx.state.scroll_y = f_end.saturating_sub(viewport_h);
        }
    }
    let max_scroll = total_y.saturating_sub(viewport_h);
    if ctx.state.scroll_y > max_scroll {
        ctx.state.scroll_y = max_scroll;
    }

    let scroll_y = ctx.state.scroll_y;
    let vis_end = scroll_y + viewport_h;
    let mut screen_cursor: Option<(u16, u16)> = None;

    // Pass 2: Render visible cards into per-card buffers and blit visible rows.
    if let Some(m) = new_note_measure {
        if m.virtual_y + m.height > scroll_y && m.virtual_y < vis_end {
            let mut card_buf = Buffer::empty(Rect::new(0, 0, card_width, m.height as u16));
            let rel_cursor = if let Some(InlineEdit::NewNote {
                kind,
                field,
                title_input,
                content_input,
            }) = ctx.state.inline_edit.as_mut()
            {
                render_new_note_card(
                    Rect::new(0, 0, card_width, m.height as u16),
                    &mut card_buf,
                    *kind,
                    *field,
                    title_input,
                    content_input,
                )
            } else {
                None
            };
            if let Some((cx, cy)) = rel_cursor {
                let vy = m.virtual_y + usize::from(cy);
                if vy >= scroll_y && vy < vis_end {
                    screen_cursor = Some((area.x + cx, area.y + (vy - scroll_y) as u16));
                }
            }
            blit_card(&card_buf, m.virtual_y, scroll_y, area, buf);
        }
    }

    for (note, m) in ctx.visible_notes.iter().zip(note_measures.iter()) {
        if m.virtual_y + m.height <= scroll_y || m.virtual_y >= vis_end {
            continue;
        }

        let is_focused = focused_note_id == Some(note.id.as_str());
        let is_editing_this = ctx
            .state
            .inline_edit
            .as_ref()
            .is_some_and(|e| e.note_id() == Some(note.id.as_str()));
        let is_folded = ctx.folded_ids.contains(&note.id) && !is_editing_this;

        let mut card_buf = Buffer::empty(Rect::new(0, 0, card_width, m.height as u16));
        let rel_cursor = render_note_card(
            Rect::new(0, 0, card_width, m.height as u16),
            &mut card_buf,
            note,
            now,
            is_focused,
            focused_item_id,
            is_folded,
            ctx.hide_completed,
            if is_editing_this {
                ctx.state.inline_edit.as_mut()
            } else {
                None
            },
            ctx.hyperlinks,
        );

        if let Some((cx, cy)) = rel_cursor {
            let vy = m.virtual_y + usize::from(cy);
            if vy >= scroll_y && vy < vis_end {
                screen_cursor = Some((area.x + cx, area.y + (vy - scroll_y) as u16));
            }
        }
        blit_card(&card_buf, m.virtual_y, scroll_y, area, buf);
    }

    screen_cursor
}

fn blit_card(
    card_buf: &Buffer,
    virtual_y: usize,
    scroll_y: usize,
    viewport: Rect,
    dst: &mut Buffer,
) {
    let card_h = usize::from(card_buf.area.height);
    let card_w = card_buf.area.width.min(viewport.width);
    let viewport_h = usize::from(viewport.height);

    let start_row = scroll_y.saturating_sub(virtual_y);
    let end_row = (scroll_y + viewport_h)
        .saturating_sub(virtual_y)
        .min(card_h);

    for row in start_row..end_row {
        let dst_y = viewport.y + (virtual_y + row - scroll_y) as u16;
        let src_y = row as u16;
        for x in 0..card_w {
            dst[(viewport.x + x, dst_y)] = card_buf[(x, src_y)].clone();
        }
    }
}

fn render_empty_stream(
    area: Rect,
    buf: &mut Buffer,
    tab: NoteTab,
    color_filter: Option<NoteColor>,
    has_query: bool,
) {
    let msg = if has_query || color_filter.is_some() {
        "No notes match the active filter. Press Esc to clear."
    } else {
        match tab {
            NoteTab::All => "No notes yet. Press n for a new note or N for a checklist.",
            NoteTab::Pinned => "No pinned notes. Press p on a note to pin it.",
            NoteTab::Lists => "No checklists yet. Press N to create a new checklist.",
            NoteTab::Archive => "Archive is empty. Press a on a note to archive it.",
            NoteTab::Trash => "Trash is empty.",
        }
    };

    let y = area.y + area.height / 3;
    let rect = Rect::new(area.x, y, area.width, 1);
    Paragraph::new(Line::from(Span::styled(msg, theme::muted_style())))
        .alignment(Alignment::Center)
        .style(theme::base_style())
        .render(rect, buf);
}

fn measure_note_card(
    note: &Note,
    inner_width: usize,
    is_folded: bool,
    hide_completed: bool,
    is_focused: bool,
    focused_item_id: Option<&str>,
    active_edit: Option<&InlineEdit>,
) -> (usize, Option<(usize, usize)>) {
    if is_folded {
        let h = 3;
        return (h, if is_focused { Some((0, h)) } else { None });
    }

    let mut content_rows = 0usize;
    let mut focus_span: Option<(usize, usize)> = None;

    // Inline title edit row at top of card body
    if matches!(active_edit, Some(InlineEdit::NoteTitle { .. })) {
        content_rows += 1;
        focus_span = Some((0, 3));
    }

    match note.kind {
        NoteKind::Note => {
            if let Some(InlineEdit::NoteBody { input, .. }) = active_edit {
                let edit_h = input.wrap_lines(inner_width).len().clamp(3, 12);
                let start = 1 + content_rows;
                content_rows += edit_h;
                focus_span = Some((0, start + edit_h + 1));
            } else if note.body.trim().is_empty() {
                content_rows += 1;
            } else {
                let mut body_rows = 0usize;
                for line in note.body.split('\n') {
                    body_rows += wrap_text_line(line, inner_width).len();
                }
                content_rows += body_rows.max(1);
            }
        }
        NoteKind::Checklist => {
            let visible_items: Vec<(usize, &crate::model::ChecklistItem)> = note
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| !hide_completed || !it.checked)
                .collect();
            let hidden_completed = note.items.len().saturating_sub(visible_items.len());

            let insert_idx = match active_edit {
                Some(InlineEdit::NewChecklistItem { insert_index, .. }) => Some(*insert_index),
                _ => None,
            };

            let item_text_w = inner_width.saturating_sub(4).max(1);
            let mut inserted_rendered = false;

            for (orig_idx, item) in &visible_items {
                if let Some(ins) = insert_idx {
                    if !inserted_rendered && ins <= *orig_idx {
                        let row_y = 1 + content_rows;
                        content_rows += 1;
                        focus_span = Some((row_y.saturating_sub(1), row_y + 2));
                        inserted_rendered = true;
                    }
                }

                let is_editing_item = matches!(
                    active_edit,
                    Some(InlineEdit::ChecklistItem { item_id, .. }) if item_id == &item.id
                );
                let row_start = 1 + content_rows;
                let item_rows = if is_editing_item {
                    1
                } else {
                    wrap_text_line(&item.text, item_text_w).len().max(1)
                };
                content_rows += item_rows;
                if is_focused && focused_item_id == Some(item.id.as_str()) && focus_span.is_none() {
                    focus_span = Some((row_start.saturating_sub(1), row_start + item_rows + 1));
                }
            }

            if insert_idx.is_some() && !inserted_rendered {
                let row_y = 1 + content_rows;
                content_rows += 1;
                focus_span = Some((row_y.saturating_sub(1), row_y + 2));
            }

            if visible_items.is_empty() && insert_idx.is_none() {
                content_rows += 1;
            }

            if hidden_completed > 0 {
                content_rows += 1;
            }
        }
    }

    if !note.labels.is_empty() {
        content_rows += 1;
    }

    let total_h = (content_rows + 2).max(3);
    if is_focused && focus_span.is_none() {
        focus_span = Some((0, total_h.min(6)));
    }
    if let Some((a, b)) = focus_span {
        focus_span = Some((a.min(total_h), b.min(total_h)));
    }
    (total_h, focus_span)
}

fn render_new_note_card(
    area: Rect,
    buf: &mut Buffer,
    kind: NoteKind,
    field: NewNoteField,
    title_input: &mut ViInput,
    content_input: &mut ViInput,
) -> Option<(u16, u16)> {
    let kind_label = match kind {
        NoteKind::Note => "New Note",
        NoteKind::Checklist => "New Checklist",
    };
    let mode_label = match field {
        NewNoteField::Title => match title_input.mode() {
            ViMode::Insert => "INSERT",
            ViMode::Normal => "NORMAL",
        },
        NewNoteField::Content => match content_input.mode() {
            ViMode::Insert => "INSERT",
            ViMode::Normal => "NORMAL",
        },
    };

    let block = Block::default()
        .title(Line::from(vec![
            Span::styled(
                format!(" ▸ {kind_label} "),
                Style::default()
                    .fg(theme::MOCHA_LAVENDER)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("[{mode_label}] "),
                Style::default().fg(theme::MOCHA_PEACH).bg(Color::Reset),
            ),
        ]))
        .title(
            Line::from(Span::styled(
                " Ctrl-s save · Esc cancel ",
                theme::muted_style(),
            ))
            .alignment(Alignment::Right),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(
            Style::default()
                .fg(theme::MOCHA_LAVENDER)
                .add_modifier(Modifier::BOLD),
        )
        .style(theme::base_style());

    let inner = block.inner(area);
    block.render(area, buf);

    if inner.height < 3 || inner.width < 8 {
        return None;
    }

    // Row 0: Title input
    let title_label = "Title: ";
    buf.set_line(
        inner.x,
        inner.y,
        &Line::from(Span::styled(
            title_label,
            if field == NewNoteField::Title {
                theme::heading_style()
            } else {
                theme::muted_style()
            },
        )),
        inner.width,
    );
    let lw = title_label.width() as u16;
    let title_area = Rect::new(inner.x + lw, inner.y, inner.width.saturating_sub(lw), 1);
    let c1 = title_input.render(title_area, buf, field == NewNoteField::Title);

    // Row 1: Section label
    let content_header = match kind {
        NoteKind::Note => "Body (Ctrl-s to save):",
        NoteKind::Checklist => "First item (Enter or Ctrl-s to save):",
    };
    buf.set_line(
        inner.x,
        inner.y + 1,
        &Line::from(Span::styled(
            content_header,
            if field == NewNoteField::Content {
                theme::heading_style()
            } else {
                theme::muted_style()
            },
        )),
        inner.width,
    );

    // Rows 2..: Content input
    let content_h = inner.height.saturating_sub(2);
    let c2 = if kind == NoteKind::Checklist {
        let prefix = "☐ ";
        buf.set_line(
            inner.x,
            inner.y + 2,
            &Line::from(Span::styled(prefix, theme::subtext_style())),
            inner.width,
        );
        let pw = prefix.width() as u16;
        let item_area = Rect::new(inner.x + pw, inner.y + 2, inner.width.saturating_sub(pw), 1);
        content_input.render(item_area, buf, field == NewNoteField::Content)
    } else {
        let body_area = Rect::new(inner.x, inner.y + 2, inner.width, content_h);
        content_input.render(body_area, buf, field == NewNoteField::Content)
    };

    match field {
        NewNoteField::Title => c1,
        NewNoteField::Content => c2,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_note_card(
    area: Rect,
    buf: &mut Buffer,
    note: &Note,
    now: chrono::DateTime<Local>,
    is_focused: bool,
    focused_item_id: Option<&str>,
    is_folded: bool,
    hide_completed: bool,
    mut active_edit: Option<&mut InlineEdit>,
    hyperlinks: &mut HyperlinkRegistry,
) -> Option<(u16, u16)> {
    // Border color from note.color.accent_color(), brightened & bold when focused
    let base_border_fg = note.color.accent_color().unwrap_or(if is_focused {
        theme::MOCHA_LAVENDER
    } else {
        theme::MOCHA_SURFACE2
    });
    let border_style = if is_focused {
        Style::default()
            .fg(base_border_fg)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(base_border_fg).bg(Color::Reset)
    };

    // Top-left title: cursor marker + pin badge + note title
    let mut title_spans: Vec<Span<'static>> = Vec::new();
    title_spans.push(Span::styled(" ", theme::base_style()));
    if is_focused {
        title_spans.push(Span::styled(
            "▸ ",
            Style::default()
                .fg(theme::MOCHA_PEACH)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if is_folded {
        title_spans.push(Span::styled(
            "▶ ",
            Style::default().fg(theme::MOCHA_OVERLAY1).bg(Color::Reset),
        ));
    }
    if note.pinned {
        title_spans.push(Span::styled(
            "★ ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let display_title = if note.title.trim().is_empty() {
        "(untitled)".to_string()
    } else {
        note.title.clone()
    };
    let title_style = if is_focused {
        Style::default()
            .fg(note.color.accent_color().unwrap_or(theme::MOCHA_TEXT))
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    } else if note.title.trim().is_empty() {
        theme::muted_style()
    } else {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    };
    title_spans.push(Span::styled(display_title, title_style));

    if let Some(edit) = active_edit.as_deref() {
        let m = match edit.active_vi_mode() {
            ViMode::Insert => " [INSERT]",
            ViMode::Normal => " [NORMAL]",
        };
        title_spans.push(Span::styled(
            m,
            Style::default().fg(theme::MOCHA_PEACH).bg(Color::Reset),
        ));
    }
    title_spans.push(Span::styled(" ", theme::base_style()));

    // Top-right metadata: item summary / timestamp
    let ts = format_smart_timestamp(note.updated_at, now);
    let right_meta = match note.kind {
        NoteKind::Checklist => {
            let unchecked = note.unchecked_count();
            let total = note.items.len();
            if total == 0 {
                format!(" 0 items · {ts} ")
            } else {
                format!(" {unchecked}/{total} left · {ts} ")
            }
        }
        NoteKind::Note => format!(" {ts} "),
    };

    let block = Block::default()
        .title(Line::from(title_spans))
        .title(
            Line::from(Span::styled(right_meta, theme::muted_style())).alignment(Alignment::Right),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(theme::base_style());

    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    // Folded 1-line summary card
    if is_folded {
        let summary = folded_summary(note);
        let text = truncate_width(&summary, usize::from(inner.width));
        let row_style = if is_focused {
            theme::cursor_row_style()
        } else {
            theme::muted_style()
        };
        buf.set_line(
            inner.x,
            inner.y,
            &Line::from(Span::styled(text, row_style)),
            inner.width,
        );
        return None;
    }

    let mut cur_y = inner.y;
    let max_y = inner.y + inner.height;
    let mut cursor_pos: Option<(u16, u16)> = None;

    // Inline title editor row if active
    if let Some(InlineEdit::NoteTitle { input, .. }) = active_edit.as_deref_mut() {
        if cur_y < max_y {
            let prefix = "Title: ";
            buf.set_line(
                inner.x,
                cur_y,
                &Line::from(Span::styled(prefix, theme::heading_style())),
                inner.width,
            );
            let pw = prefix.width() as u16;
            let field = Rect::new(inner.x + pw, cur_y, inner.width.saturating_sub(pw), 1);
            cursor_pos = input.render(field, buf, true);
            cur_y += 1;
        }
    }

    let labels_reserve: u16 = if note.labels.is_empty() { 0 } else { 1 };
    let body_max_y = max_y.saturating_sub(labels_reserve);

    match note.kind {
        NoteKind::Note => {
            if let Some(InlineEdit::NoteBody { input, .. }) = active_edit.as_deref_mut() {
                if cur_y < body_max_y {
                    let edit_area = Rect::new(inner.x, cur_y, inner.width, body_max_y - cur_y);
                    cursor_pos = input.render(edit_area, buf, true);
                }
            } else if note.body.trim().is_empty() {
                if cur_y < body_max_y {
                    buf.set_line(
                        inner.x,
                        cur_y,
                        &Line::from(Span::styled(
                            "(empty note — press e to edit)",
                            theme::dim_style(),
                        )),
                        inner.width,
                    );
                }
            } else {
                let w = usize::from(inner.width);
                for raw_line in note.body.split('\n') {
                    let is_heading = raw_line.trim_start().starts_with('#');
                    let base = if is_heading {
                        theme::heading_style()
                    } else {
                        theme::text_style()
                    };
                    for wrapped in wrap_text_line(raw_line, w) {
                        if cur_y >= body_max_y {
                            break;
                        }
                        let line = style_line_with_links(&wrapped, base, hyperlinks);
                        buf.set_line(inner.x, cur_y, &line, inner.width);
                        cur_y += 1;
                    }
                    if cur_y >= body_max_y {
                        break;
                    }
                }
            }
        }
        NoteKind::Checklist => {
            let visible_items: Vec<(usize, &crate::model::ChecklistItem)> = note
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| !hide_completed || !it.checked)
                .collect();
            let hidden_completed = note.items.len().saturating_sub(visible_items.len());

            let insert_idx = match active_edit.as_deref() {
                Some(InlineEdit::NewChecklistItem { insert_index, .. }) => Some(*insert_index),
                _ => None,
            };

            let item_text_w = usize::from(inner.width).saturating_sub(4).max(1);
            let mut inserted_rendered = false;

            for (orig_idx, item) in &visible_items {
                if let Some(ins) = insert_idx {
                    if !inserted_rendered && ins <= *orig_idx {
                        if let Some(InlineEdit::NewChecklistItem { input, .. }) =
                            active_edit.as_deref_mut()
                        {
                            if cur_y < body_max_y {
                                cursor_pos = render_inline_item_input(
                                    Rect::new(inner.x, cur_y, inner.width, 1),
                                    buf,
                                    false,
                                    input,
                                );
                                cur_y += 1;
                            }
                        }
                        inserted_rendered = true;
                    }
                }

                if cur_y >= body_max_y {
                    break;
                }

                let is_editing_this_item = matches!(
                    active_edit.as_deref(),
                    Some(InlineEdit::ChecklistItem { item_id, .. }) if item_id == &item.id
                );

                if is_editing_this_item {
                    if let Some(InlineEdit::ChecklistItem { input, .. }) =
                        active_edit.as_deref_mut()
                    {
                        cursor_pos = render_inline_item_input(
                            Rect::new(inner.x, cur_y, inner.width, 1),
                            buf,
                            item.checked,
                            input,
                        );
                        cur_y += 1;
                    }
                    continue;
                }

                let item_focused = is_focused && focused_item_id == Some(item.id.as_str());
                let row_bg = if item_focused {
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                };

                let marker = if item_focused { "▸ " } else { "  " };
                let checkbox = if item.checked { "☑ " } else { "☐ " };
                let checkbox_style = if item.checked {
                    Style::default().fg(theme::MOCHA_GREEN).bg(row_bg)
                } else {
                    Style::default().fg(theme::MOCHA_SUBTEXT0).bg(row_bg)
                };
                let text_style = if item.checked {
                    Style::default()
                        .fg(theme::MOCHA_OVERLAY1)
                        .bg(row_bg)
                        .add_modifier(Modifier::CROSSED_OUT)
                } else {
                    Style::default().fg(theme::MOCHA_TEXT).bg(row_bg)
                };

                let wrapped = wrap_text_line(&item.text, item_text_w);
                for (w_idx, seg) in wrapped.iter().enumerate() {
                    if cur_y >= body_max_y {
                        break;
                    }
                    // Fill row background when focused so selection highlight spans full width
                    if item_focused {
                        for x in inner.x..inner.x + inner.width {
                            buf[(x, cur_y)]
                                .set_symbol(" ")
                                .set_style(theme::cursor_row_style());
                        }
                    }

                    let mut spans: Vec<Span<'static>> = Vec::new();
                    if w_idx == 0 {
                        spans.push(Span::styled(
                            marker,
                            Style::default()
                                .fg(theme::MOCHA_PEACH)
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::styled(checkbox, checkbox_style));
                    } else {
                        spans.push(Span::styled("    ", Style::default().bg(row_bg)));
                    }
                    let linked = style_spans_with_links(seg, text_style, hyperlinks);
                    spans.extend(linked);
                    buf.set_line(inner.x, cur_y, &Line::from(spans), inner.width);
                    cur_y += 1;
                }
            }

            if insert_idx.is_some() && !inserted_rendered && cur_y < body_max_y {
                if let Some(InlineEdit::NewChecklistItem { input, .. }) = active_edit {
                    cursor_pos = render_inline_item_input(
                        Rect::new(inner.x, cur_y, inner.width, 1),
                        buf,
                        false,
                        input,
                    );
                    cur_y += 1;
                }
            }

            if visible_items.is_empty() && insert_idx.is_none() && cur_y < body_max_y {
                let empty_msg = if hidden_completed > 0 {
                    "(all items completed — press H to show or o to add)"
                } else {
                    "(empty list — press o to add item)"
                };
                buf.set_line(
                    inner.x,
                    cur_y,
                    &Line::from(Span::styled(empty_msg, theme::dim_style())),
                    inner.width,
                );
                cur_y += 1;
            }

            if hidden_completed > 0 && cur_y < body_max_y {
                buf.set_line(
                    inner.x,
                    cur_y,
                    &Line::from(Span::styled(
                        format!("  +{hidden_completed} completed hidden (H to show)"),
                        theme::muted_style(),
                    )),
                    inner.width,
                );
            }
        }
    }

    // Optional label tag row at bottom of card
    if !note.labels.is_empty() && body_max_y < max_y {
        let tags: Vec<Span<'static>> = note
            .labels
            .iter()
            .flat_map(|lb| {
                [
                    Span::styled(
                        format!("#{lb}"),
                        Style::default().fg(theme::MOCHA_SAPPHIRE).bg(Color::Reset),
                    ),
                    Span::styled(" ", theme::base_style()),
                ]
            })
            .collect();
        buf.set_line(inner.x, body_max_y, &Line::from(tags), inner.width);
    }

    cursor_pos
}

fn render_inline_item_input(
    area: Rect,
    buf: &mut Buffer,
    checked: bool,
    input: &mut ViInput,
) -> Option<(u16, u16)> {
    let prefix = if checked { "▸ ☑ " } else { "▸ ☐ " };
    buf.set_line(
        area.x,
        area.y,
        &Line::from(vec![
            Span::styled(
                "▸ ",
                Style::default()
                    .fg(theme::MOCHA_PEACH)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(if checked { "☑ " } else { "☐ " }, theme::subtext_style()),
        ]),
        area.width,
    );
    let pw = prefix.width() as u16;
    if area.width <= pw {
        return None;
    }
    let field = Rect::new(area.x + pw, area.y, area.width - pw, 1);
    input.render(field, buf, true)
}

fn folded_summary(note: &Note) -> String {
    match note.kind {
        NoteKind::Checklist => {
            let total = note.items.len();
            let unchecked = note.unchecked_count();
            let preview = note
                .items
                .iter()
                .find(|it| !it.checked)
                .or_else(|| note.items.first())
                .map(|it| it.text.as_str())
                .unwrap_or("empty list");
            format!("{total} items ({unchecked} unchecked) · {preview}")
        }
        NoteKind::Note => {
            let first = note
                .body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("(empty note)");
            first.to_string()
        }
    }
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"https?://[^\s<>"'`]+"#).expect("valid URL regex"))
}

fn trim_trailing_punct(url: &str) -> &str {
    url.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}'])
}

fn style_line_with_links(
    text: &str,
    base: Style,
    hyperlinks: &mut HyperlinkRegistry,
) -> Line<'static> {
    Line::from(style_spans_with_links(text, base, hyperlinks))
}

fn style_spans_with_links(
    text: &str,
    base: Style,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<Span<'static>> {
    let re = url_regex();
    let mut spans = Vec::new();
    let mut last = 0usize;

    for m in re.find_iter(text) {
        let raw = m.as_str();
        let clean = trim_trailing_punct(raw);
        let clean_end = m.start() + clean.len();
        if m.start() > last {
            spans.push(Span::styled(text[last..m.start()].to_string(), base));
        }
        if !clean.is_empty() {
            let tag = hyperlinks.register(clean);
            let mut lstyle = theme::link_style().underline_color(tag);
            if let Some(bg) = base.bg {
                lstyle = lstyle.bg(bg);
            }
            spans.push(Span::styled(clean.to_string(), lstyle));
        }
        if clean_end < m.end() {
            spans.push(Span::styled(text[clean_end..m.end()].to_string(), base));
        }
        last = m.end();
    }

    if last < text.len() {
        spans.push(Span::styled(text[last..].to_string(), base));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ChecklistItem;
    use chrono::DateTime;

    fn sample_note(id: &str, title: &str, kind: NoteKind) -> Note {
        let ts = DateTime::from_timestamp(1_735_000_000, 0).unwrap();
        Note {
            id: id.into(),
            title: title.into(),
            kind,
            body: String::new(),
            items: Vec::new(),
            pinned: false,
            archived: false,
            trashed: false,
            color: NoteColor::Default,
            labels: Vec::new(),
            created_at: ts,
            updated_at: ts,
        }
    }

    fn hint_keys(hints: &[KeyHint]) -> Vec<&str> {
        hints
            .iter()
            .filter(|h| h.enabled)
            .map(|h| h.key.as_ref())
            .collect()
    }

    #[test]
    fn footer_hints_empty_stream_omits_note_and_checklist_noop_bindings() {
        let ctx = FooterHintContext {
            tab: NoteTab::All,
            is_authenticated: true,
            has_notes: false,
            focused_kind: None,
            focused_is_folded: false,
            focused_has_item: false,
            focused_can_reorder: false,
            focused_has_completed: false,
            focused_is_pinned: false,
            focused_is_archived: false,
            hide_completed: false,
            can_undo: false,
            has_active_filter_or_search: false,
            editing_mode: None,
        };
        let hints = build_footer_hints(ctx);
        let keys = hint_keys(&hints);
        assert!(keys.contains(&"n"));
        assert!(keys.contains(&"N"));
        assert!(keys.contains(&"/"));
        assert!(keys.contains(&"S"));
        // Must NOT emit note/item-only bindings on an empty stream
        for forbidden in ["j/k", "Space", "e", "t", "p", "c", "a", "D", "v", "z", "u"] {
            assert!(!keys.contains(&forbidden), "unexpected hint {forbidden}");
        }
    }

    #[test]
    fn footer_hints_text_note_omits_checklist_only_bindings() {
        let ctx = FooterHintContext {
            tab: NoteTab::All,
            is_authenticated: true,
            has_notes: true,
            focused_kind: Some(NoteKind::Note),
            focused_is_folded: false,
            focused_has_item: false,
            focused_can_reorder: false,
            focused_has_completed: false,
            focused_is_pinned: false,
            focused_is_archived: false,
            hide_completed: false,
            can_undo: true,
            has_active_filter_or_search: false,
            editing_mode: None,
        };
        let hints = build_footer_hints(ctx);
        let keys = hint_keys(&hints);
        assert!(keys.contains(&"j/k"));
        assert!(keys.contains(&"e"));
        assert!(keys.contains(&"t"));
        assert!(keys.contains(&"v"));
        assert!(keys.contains(&"u"));
        // Checklist-only actions must not appear on plain notes
        for forbidden in ["Space", "o", "d", "[/]", "H"] {
            assert!(!keys.contains(&forbidden), "unexpected hint {forbidden}");
        }
    }

    #[test]
    fn footer_hints_checklist_item_includes_checklist_actions() {
        let ctx = FooterHintContext {
            tab: NoteTab::Lists,
            is_authenticated: true,
            has_notes: true,
            focused_kind: Some(NoteKind::Checklist),
            focused_is_folded: false,
            focused_has_item: true,
            focused_can_reorder: true,
            focused_has_completed: true,
            focused_is_pinned: true,
            focused_is_archived: false,
            hide_completed: true,
            can_undo: false,
            has_active_filter_or_search: false,
            editing_mode: None,
        };
        let hints = build_footer_hints(ctx);
        let keys = hint_keys(&hints);
        for expected in ["Space", "e", "o", "d", "[/]", "H", "t", "v", "p"] {
            assert!(keys.contains(&expected), "missing hint {expected}");
        }
        assert!(hints.iter().any(|h| h.key == "p" && h.label == "Unpin"));
        assert!(hints.iter().any(|h| h.key == "H" && h.label == "Show done"));
    }

    #[test]
    fn footer_hints_trash_tab_only_emits_trash_valid_bindings() {
        let ctx = FooterHintContext {
            tab: NoteTab::Trash,
            is_authenticated: true,
            has_notes: true,
            focused_kind: Some(NoteKind::Checklist),
            focused_is_folded: false,
            focused_has_item: true,
            focused_can_reorder: true,
            focused_has_completed: true,
            focused_is_pinned: false,
            focused_is_archived: false,
            hide_completed: false,
            can_undo: false,
            has_active_filter_or_search: false,
            editing_mode: None,
        };
        let hints = build_footer_hints(ctx);
        let keys = hint_keys(&hints);
        assert!(hints.iter().any(|h| h.key == "u" && h.label == "Restore"));
        assert!(hints
            .iter()
            .any(|h| h.key == "D" && h.label == "Delete forever"));
        for forbidden in ["Space", "e", "o", "d", "p", "a", "c", "n/N"] {
            assert!(
                !keys.contains(&forbidden),
                "unexpected Trash hint {forbidden}"
            );
        }
    }

    #[test]
    fn footer_hints_edit_mode_emits_only_editor_bindings() {
        let ctx = FooterHintContext {
            tab: NoteTab::All,
            is_authenticated: true,
            has_notes: true,
            focused_kind: Some(NoteKind::Note),
            focused_is_folded: false,
            focused_has_item: false,
            focused_can_reorder: false,
            focused_has_completed: false,
            focused_is_pinned: false,
            focused_is_archived: false,
            hide_completed: false,
            can_undo: true,
            has_active_filter_or_search: true,
            editing_mode: Some(EditHintKind::MultiLine),
        };
        let hints = build_footer_hints(ctx);
        let keys = hint_keys(&hints);
        assert_eq!(keys, vec!["Ctrl-s", "Esc"]);
    }

    #[test]
    fn footer_hints_shows_login_only_when_unauthenticated() {
        let mut ctx = FooterHintContext {
            tab: NoteTab::All,
            is_authenticated: false,
            has_notes: false,
            focused_kind: None,
            focused_is_folded: false,
            focused_has_item: false,
            focused_can_reorder: false,
            focused_has_completed: false,
            focused_is_pinned: false,
            focused_is_archived: false,
            hide_completed: false,
            can_undo: false,
            has_active_filter_or_search: false,
            editing_mode: None,
        };
        let unauth_hints = build_footer_hints(ctx);
        assert!(unauth_hints
            .iter()
            .any(|h| h.enabled && h.key == "L" && h.label == "Login"));

        ctx.is_authenticated = true;
        let auth_hints = build_footer_hints(ctx);
        assert!(!auth_hints.iter().any(|h| h.key == "L"));
    }

    #[test]
    fn card_stream_renders_transparent_cards_colored_borders_folded_summary_and_osc8() {
        let mut text_note = sample_note("n1", "Design Doc", NoteKind::Note);
        text_note.pinned = true;
        text_note.color = NoteColor::Teal;
        text_note.body = "Read https://example.com/spec for details".into();

        let mut list_note = sample_note("n2", "Shopping", NoteKind::Checklist);
        list_note.color = NoteColor::Yellow;
        list_note.items = vec![
            ChecklistItem {
                id: "i1".into(),
                text: "Milk".into(),
                checked: false,
            },
            ChecklistItem {
                id: "i2".into(),
                text: "Bread".into(),
                checked: true,
            },
        ];

        let mut folded_note = sample_note("n3", "Collapsed Note", NoteKind::Note);
        folded_note.body = "First line snippet".into();

        let notes = vec![&text_note, &list_note, &folded_note];
        let mut folded_ids = HashSet::new();
        folded_ids.insert("n3".to_string());

        let stops = build_stream_stops(&notes, &folded_ids, true);
        assert_eq!(stops.len(), 3); // n1, n2/i1 (i2 hidden), n3 folded

        let mut state = StreamViewState::default();
        let mut hyperlinks = HyperlinkRegistry::new();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);

        let mut ctx = StreamRenderContext {
            active_tab: NoteTab::All,
            color_filter: None,
            hide_completed: true,
            folded_ids: &folded_ids,
            visible_notes: &notes,
            stops: &stops,
            syncing: false,
            state: &mut state,
            hyperlinks: &mut hyperlinks,
        };
        render_stream(area, &mut buf, &mut ctx);

        // Active tab uses TINT_ACTIVE_TAB_BG without underline
        assert_eq!(buf[(1, 0)].bg, theme::TINT_ACTIVE_TAB_BG);
        assert!(!buf[(1, 0)].modifier.contains(Modifier::UNDERLINED));

        // First card (y = 1) has rounded Teal border and transparent Color::Reset background
        assert_eq!(buf[(0, 1)].symbol(), "╭");
        assert_eq!(buf[(0, 1)].fg, theme::MOCHA_TEAL);
        assert_eq!(buf[(0, 1)].bg, Color::Reset);
        assert_eq!(buf[(1, 2)].bg, Color::Reset);

        // OSC 8 hyperlink was registered
        assert_eq!(hyperlinks.urls(), &["https://example.com/spec".to_string()]);

        // Rendered text contains folded snippet and hidden completed indicator
        let screen_text: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen_text.contains("Design Doc"));
        assert!(screen_text.contains("Milk"));
        assert!(screen_text.contains("+1 completed hidden (H to show)"));
        assert!(screen_text.contains("First line snippet"));
    }
}
