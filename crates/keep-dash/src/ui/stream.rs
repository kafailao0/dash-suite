//! Balanced 3-zone pill header, single-column rounded card stream, in-place Vi editing,
//! and context-sensitive 2-row footer hint predicate for `keep-dash`.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Instant;

use chrono::Local;
use dash_ui::footer::{KeyHint, SPINNER_FRAMES};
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

use crate::diff::unescape_keep_markdown;
use crate::model::{AttachmentInfo, Note, NoteColor, NoteKind, NoteTab};
use crate::ui::{format_compact_card_date, truncate_width, wrap_text_line};

/// Nerd Font `nf-md-lightbulb` (`󰌵`) icon shown in the header.
pub const ICON_LIGHTBULB: &str = "\u{f0335}";
/// Nerd Font `nf-md-pin` (`󰐃`) icon shown on pinned cards.
pub const ICON_PIN: &str = "\u{f0403}";
/// Nerd Font attachment icons (`image`, `drawing`, `audio`, `file`).
pub const ICON_IMAGE: &str = "\u{f02e9}";
pub const ICON_DRAWING: &str = "\u{f03eb}";
pub const ICON_AUDIO: &str = "\u{f057e}";
pub const ICON_FILE: &str = "\u{f0066}";
/// Nerd Font left rounded pill cap (``).
pub const PILL_LEFT: &str = "\u{e0b6}";
/// Nerd Font right rounded pill cap (``).
pub const PILL_RIGHT: &str = "\u{e0b4}";

/// Uniform inner horizontal padding inside every note card:
/// 2 spaces after left `│` border, at least 1 space before right `│` border.
const CARD_PAD_LEFT: usize = 2;
const CARD_PAD_RIGHT: usize = 1;
const CARD_PAD_TOTAL: usize = CARD_PAD_LEFT + CARD_PAD_RIGHT;
/// Prefix width for checklist items: `"[ ] "` / `"[x] "` (4 columns).
const CHECKBOX_PREFIX_W: usize = 4;

// ---------------------------------------------------------------------------
// Live Tab Counts & Relative Sync Formatting
// ---------------------------------------------------------------------------

/// Live note counts rendered on the header tabs (`All`, `Pinned`, `Lists`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabCounts {
    pub all: usize,
    pub pinned: usize,
    pub lists: usize,
}

impl TabCounts {
    pub fn from_notes(notes: &[Note]) -> Self {
        let mut counts = Self::default();
        for note in notes {
            if note.is_active() {
                counts.all += 1;
                if note.pinned {
                    counts.pinned += 1;
                }
                if note.kind == NoteKind::Checklist {
                    counts.lists += 1;
                }
            }
        }
        counts
    }
}

/// Format the right-aligned relative sync status shown in the header.
pub fn format_sync_status(
    syncing: bool,
    spinner_tick: usize,
    last_synced_at: Option<Instant>,
    now: Instant,
) -> String {
    if syncing {
        let frame = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
        return format!("{frame} syncing...");
    }
    match last_synced_at {
        Some(ts) => {
            let secs = now.saturating_duration_since(ts).as_secs();
            if secs < 5 {
                "synced: just now".to_string()
            } else if secs < 60 {
                format!("synced: {secs}s ago")
            } else if secs < 3600 {
                format!("synced: {}m ago", secs / 60)
            } else {
                format!("synced: {}h ago", secs / 3600)
            }
        }
        None => "not synced".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Stream Focus Stops
// ---------------------------------------------------------------------------

/// A navigable stop in the single-column card stream.
///
/// For folded notes, plain text notes, or checklists with no visible items,
/// `item_id` is `None`. For unfolded checklists with visible items, each visible
/// checklist item (unchecked first, then checked when `!hide_completed`) is a stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamStop {
    pub note_id: String,
    pub item_id: Option<String>,
}

/// Build the ordered list of navigable stops for the visible notes, using
/// [`Note::visible_item_indices`] so navigation matches the rendered unchecked-first order.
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
            let vis_indices = note.visible_item_indices(hide_completed);
            if vis_indices.is_empty() {
                stops.push(StreamStop {
                    note_id: note.id.clone(),
                    item_id: None,
                });
            } else {
                for idx in vis_indices {
                    stops.push(StreamStop {
                        note_id: note.id.clone(),
                        item_id: Some(note.items[idx].id.clone()),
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
        hints.push(KeyHint::enabled("f", "Filters"));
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
    pub tab_counts: TabCounts,
    pub color_filter: Option<NoteColor>,
    pub hide_completed: bool,
    pub folded_ids: &'a HashSet<String>,
    pub visible_notes: &'a [&'a Note],
    pub stops: &'a [StreamStop],
    pub syncing: bool,
    pub spinner_tick: usize,
    pub last_synced_at: Option<Instant>,
    pub state: &'a mut StreamViewState,
    pub hyperlinks: &'a mut HyperlinkRegistry,
}

/// Apply the uniform 1-column outer horizontal margin (`left: 1, right: 1`)
/// when `area.width >= 4`.
pub fn apply_outer_margin(area: Rect) -> Rect {
    if area.width >= 4 {
        Rect::new(area.x + 1, area.y, area.width - 2, area.height)
    } else {
        area
    }
}

/// Render the balanced 3-zone pill header, optional inline local filter bar,
/// and single-column card stream inside `area` (caller applies [`apply_outer_margin`]).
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
        ctx.tab_counts,
        ctx.color_filter,
        ctx.syncing,
        ctx.spinner_tick,
        ctx.last_synced_at,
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
    tab_counts: TabCounts,
    color_filter: Option<NoteColor>,
    syncing: bool,
    spinner_tick: usize,
    last_synced_at: Option<Instant>,
    local_filter: &str,
    backend_search: Option<&str>,
) {
    let total_w = usize::from(area.width);
    if total_w == 0 || area.height == 0 {
        return;
    }

    // 1. Left zone: bold lightbulb icon + app title (`󰌵 keep-dash`)
    let left_line = Line::from(vec![
        Span::styled(
            format!("{ICON_LIGHTBULB} "),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "keep-dash",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let left_w = left_line.width();

    // 2. Right zone: active search/filter pill (if any) + relative sync status
    let sync_text = format_sync_status(syncing, spinner_tick, last_synced_at, Instant::now());
    let sync_style = if syncing {
        Style::default().fg(theme::MOCHA_SKY).bg(Color::Reset)
    } else {
        Style::default().fg(theme::MOCHA_OVERLAY1).bg(Color::Reset)
    };

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if let Some(q) = backend_search {
        right_spans.push(Span::styled(
            format!(" Search: \"{}\" ", truncate_width(q, 18)),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(theme::TINT_HIGHLIGHT_BG)
                .add_modifier(Modifier::BOLD),
        ));
        right_spans.push(Span::styled("  ", theme::base_style()));
    } else if !local_filter.is_empty() {
        right_spans.push(Span::styled(
            format!(" Filter: \"{}\" ", truncate_width(local_filter, 16)),
            Style::default()
                .fg(theme::MOCHA_SKY)
                .bg(theme::TINT_ACTIVE_TAB_BG),
        ));
        right_spans.push(Span::styled("  ", theme::base_style()));
    }
    right_spans.push(Span::styled(sync_text, sync_style));
    let right_line = Line::from(right_spans);
    let right_w = right_line.width();

    // 3. Center zone: pill active tab + live counts + generous spacing
    let tab_label_with_count = |tab: NoteTab| -> String {
        let num = tab.index() + 1;
        match tab {
            NoteTab::All => format!("{num} All ({})", tab_counts.all),
            NoteTab::Pinned => format!("{num} Pinned ({})", tab_counts.pinned),
            NoteTab::Lists => format!("{num} Lists ({})", tab_counts.lists),
            NoteTab::Archive => format!("{num} Archive"),
            NoteTab::Trash => format!("{num} Trash"),
        }
    };

    let build_center_line = |gap: &str| -> Line<'static> {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (idx, &tab) in NoteTab::all().iter().enumerate() {
            if idx > 0 {
                spans.push(Span::styled(gap.to_string(), theme::base_style()));
            }
            let text = tab_label_with_count(tab);
            if tab == active_tab {
                spans.push(Span::styled(
                    PILL_LEFT,
                    Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset),
                ));
                spans.push(Span::styled(
                    format!(" {text} "),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    PILL_RIGHT,
                    Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset),
                ));
            } else {
                spans.push(Span::styled(text, theme::inactive_tab_style()));
            }
        }

        if let Some(color) = color_filter {
            spans.push(Span::styled("  ", theme::base_style()));
            spans.push(Span::styled(
                "● ",
                Style::default()
                    .fg(color.mocha_rgb())
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                color.label().to_string(),
                Style::default().fg(color.mocha_rgb()).bg(Color::Reset),
            ));
        }

        Line::from(spans)
    };

    // Choose generous 3-space gap when it fits cleanly between left and right zones, else 2 spaces
    let avail_for_center = total_w.saturating_sub(left_w + right_w + 4);
    let center_wide = build_center_line("   ");
    let center_line = if center_wide.width() <= avail_for_center {
        center_wide
    } else {
        build_center_line("  ")
    };
    let center_w = center_line.width();

    // Paint left zone
    buf.set_line(area.x, area.y, &left_line, area.width);

    // Paint right zone
    let show_right = right_w > 0 && total_w > left_w + right_w + 2;
    let right_start = if show_right {
        let rx = area.x + area.width.saturating_sub(right_w as u16);
        buf.set_line(rx, area.y, &right_line, right_w as u16);
        usize::from(rx - area.x)
    } else {
        total_w
    };

    // Paint center zone cleanly balanced without colliding with left or right zones
    let min_center_rel = left_w + 2;
    let max_center_end = right_start.saturating_sub(2);
    if max_center_end > min_center_rel {
        let usable = max_center_end - min_center_rel;
        let ideal_rel = total_w.saturating_sub(center_w) / 2;
        let rel_x = if center_w <= usable {
            ideal_rel
                .max(min_center_rel)
                .min(max_center_end.saturating_sub(center_w))
        } else {
            min_center_rel
        };
        let draw_w = (max_center_end - rel_x) as u16;
        buf.set_line(area.x + rel_x as u16, area.y, &center_line, draw_w);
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
    // Inner width between `│` borders, minus uniform 2-left / 1-right padding
    let block_inner_w = usize::from(card_width.saturating_sub(2));
    let content_width = block_inner_w.saturating_sub(CARD_PAD_TOTAL).max(1);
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
            NoteKind::Note => content_input.wrap_lines(content_width).len().clamp(3, 10),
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
            content_width,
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
    content_width: usize,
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
                let edit_h = input.wrap_lines(content_width).len().clamp(3, 12);
                let start = 1 + content_rows;
                content_rows += edit_h;
                focus_span = Some((0, start + edit_h + 1));
            } else if note.body.trim().is_empty() {
                content_rows += 1;
            } else {
                let unescaped_body = unescape_keep_markdown(&note.body);
                let mut body_rows = 0usize;
                for line in unescaped_body.split('\n') {
                    body_rows += wrap_text_line(line, content_width).len();
                }
                content_rows += body_rows.max(1);
            }
        }
        NoteKind::Checklist => {
            let vis_indices = note.visible_item_indices(hide_completed);
            let hidden_completed = note.items.len().saturating_sub(vis_indices.len());

            let insert_idx = match active_edit {
                Some(InlineEdit::NewChecklistItem { insert_index, .. }) => Some(*insert_index),
                _ => None,
            };

            let item_text_w = content_width.saturating_sub(CHECKBOX_PREFIX_W).max(1);
            let mut inserted_rendered = false;

            for orig_idx in &vis_indices {
                let item = &note.items[*orig_idx];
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
                    let unescaped = unescape_keep_markdown(&item.text);
                    wrap_text_line(&unescaped, item_text_w).len().max(1)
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

            if vis_indices.is_empty() && insert_idx.is_none() {
                content_rows += 1;
            }

            if hidden_completed > 0 {
                content_rows += 1;
            }
        }
    }

    if !note.attachments.is_empty() {
        content_rows += 1;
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

    let border_style = Style::default()
        .fg(theme::MOCHA_BLUE)
        .bg(Color::Reset)
        .add_modifier(Modifier::BOLD);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(theme::base_style());

    let inner = block.inner(area);
    block.render(area, buf);

    // Clean top border: `╭─ ▾ New Note [INSERT] ───────  Ctrl-s save · Esc cancel ─╮`
    if area.width >= 16 {
        let left_spans = vec![
            Span::styled(" ", theme::base_style()),
            Span::styled(
                "▾ ",
                Style::default().fg(theme::MOCHA_BLUE).bg(Color::Reset),
            ),
            Span::styled(
                kind_label,
                Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" [{mode_label}] "),
                Style::default().fg(theme::MOCHA_PEACH).bg(Color::Reset),
            ),
        ];
        let right_spans = vec![Span::styled(
            "  Ctrl-s save · Esc cancel ",
            theme::muted_style().bg(Color::Reset),
        )];
        paint_card_top_border(area, buf, left_spans, right_spans);
    }

    if inner.height < 3 || inner.width < (CARD_PAD_TOTAL as u16 + 4) {
        return None;
    }

    let pad_x = inner.x + CARD_PAD_LEFT as u16;
    let content_w = inner.width.saturating_sub(CARD_PAD_TOTAL as u16);

    // Row 0: Title input
    let title_label = "Title: ";
    buf.set_line(
        pad_x,
        inner.y,
        &Line::from(Span::styled(
            title_label,
            if field == NewNoteField::Title {
                theme::heading_style()
            } else {
                theme::muted_style()
            },
        )),
        content_w,
    );
    let lw = title_label.width() as u16;
    let title_area = Rect::new(pad_x + lw, inner.y, content_w.saturating_sub(lw), 1);
    let c1 = title_input.render(title_area, buf, field == NewNoteField::Title);

    // Row 1: Section label
    let content_header = match kind {
        NoteKind::Note => "Body (Ctrl-s to save):",
        NoteKind::Checklist => "First item (Enter or Ctrl-s to save):",
    };
    buf.set_line(
        pad_x,
        inner.y + 1,
        &Line::from(Span::styled(
            content_header,
            if field == NewNoteField::Content {
                theme::heading_style()
            } else {
                theme::muted_style()
            },
        )),
        content_w,
    );

    // Rows 2..: Content input
    let content_h = inner.height.saturating_sub(2);
    let c2 = if kind == NoteKind::Checklist {
        let prefix = "[ ] ";
        buf.set_line(
            pad_x,
            inner.y + 2,
            &Line::from(Span::styled(prefix, theme::subtext_style())),
            content_w,
        );
        let pw = prefix.width() as u16;
        let item_area = Rect::new(pad_x + pw, inner.y + 2, content_w.saturating_sub(pw), 1);
        content_input.render(item_area, buf, field == NewNoteField::Content)
    } else {
        let body_area = Rect::new(pad_x, inner.y + 2, content_w, content_h);
        content_input.render(body_area, buf, field == NewNoteField::Content)
    };

    match field {
        NewNoteField::Title => c1,
        NewNoteField::Content => c2,
    }
}

/// Fill the full inner card row (`inner.x .. inner.x + inner.width`, strictly between
/// the `│` borders) with `MOCHA_SURFACE0` selection tint.
fn fill_selected_inner_row(inner: Rect, y: u16, buf: &mut Buffer) {
    let style = theme::cursor_row_style();
    for x in inner.x..inner.x + inner.width {
        buf[(x, y)].set_symbol(" ").set_style(style);
    }
}

/// Paint clean top-border title (starting after `╭─`) and right-aligned metadata
/// (ending before `─╮`) on `area.y`, leaving the horizontal `─` fill intact in between.
fn paint_card_top_border(
    area: Rect,
    buf: &mut Buffer,
    left_spans: Vec<Span<'static>>,
    right_spans: Vec<Span<'static>>,
) {
    if area.width < 6 {
        return;
    }
    let left_start = area.x + 2; // after `╭─`
    let right_limit = area.x + area.width - 2; // before `─╮`
    let inner_top_w = usize::from(right_limit.saturating_sub(left_start));

    let right_line = Line::from(right_spans);
    let right_w = right_line.width();
    let left_line = Line::from(left_spans);

    // Draw right metadata first if it fits
    let left_max_w = if right_w > 0 && right_w + 2 < inner_top_w {
        let rx = right_limit.saturating_sub(right_w as u16);
        buf.set_line(rx, area.y, &right_line, right_w as u16);
        usize::from(rx.saturating_sub(left_start)).saturating_sub(1)
    } else {
        inner_top_w
    };

    if left_max_w > 0 {
        buf.set_line(left_start, area.y, &left_line, left_max_w as u16);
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
    // Focused card uses MOCHA_BLUE border; unfocused keeps note.color accent or default border_style
    let border_style = if is_focused {
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    } else if let Some(accent) = note.color.accent_color() {
        Style::default().fg(accent).bg(Color::Reset)
    } else {
        theme::border_style().bg(Color::Reset)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(theme::base_style());

    let inner = block.inner(area);
    block.render(area, buf);

    // Top-right metadata: `  ✓ done/total  MM/DD ` (before `─╮`)
    let date_str = format_compact_card_date(note.updated_at, now);
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    right_spans.push(Span::styled("  ", theme::base_style()));
    if note.kind == NoteKind::Checklist && !note.items.is_empty() {
        let done = note.checked_count();
        let total = note.items.len();
        let prog_fg = if done == total {
            theme::MOCHA_GREEN
        } else {
            theme::MOCHA_TEAL
        };
        right_spans.push(Span::styled(
            format!("✓ {done}/{total}"),
            Style::default().fg(prog_fg).bg(Color::Reset),
        ));
        right_spans.push(Span::styled("  ", theme::base_style()));
    }
    right_spans.push(Span::styled(
        format!("{date_str} "),
        theme::muted_style().bg(Color::Reset),
    ));

    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
    let inner_top_w = usize::from(area.width.saturating_sub(4));

    // Top-left title: ` ▾ [󰐃 ]Title ` (after `╭─`, zero `▸` selection clutter)
    let chevron = if is_folded { "▸ " } else { "▾ " };
    let chevron_fg = if is_focused {
        theme::MOCHA_BLUE
    } else {
        theme::MOCHA_OVERLAY1
    };
    let mode_tag = active_edit
        .as_deref()
        .map(|edit| match edit.active_vi_mode() {
            ViMode::Insert => " [INSERT]",
            ViMode::Normal => " [NORMAL]",
        });

    let fixed_left_w = 1 // leading space
        + chevron.width()
        + if note.pinned {
            format!("{ICON_PIN} ").width()
        } else {
            0
        }
        + mode_tag.map_or(0, UnicodeWidthStr::width)
        + 1; // trailing space
    let max_title_w = inner_top_w
        .saturating_sub(right_w + fixed_left_w + 2)
        .max(4);

    let unescaped_title = unescape_keep_markdown(note.title.trim());
    let raw_title = if unescaped_title.is_empty() {
        "(untitled)"
    } else {
        unescaped_title.as_str()
    };
    let display_title = truncate_width(raw_title, max_title_w);

    let title_style = if note.title.trim().is_empty() {
        theme::muted_style().bg(Color::Reset)
    } else if is_focused {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(note.color.accent_color().unwrap_or(theme::MOCHA_TEXT))
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    };

    let mut left_spans: Vec<Span<'static>> = Vec::new();
    left_spans.push(Span::styled(" ", theme::base_style()));
    left_spans.push(Span::styled(
        chevron,
        Style::default().fg(chevron_fg).bg(Color::Reset),
    ));
    if note.pinned {
        left_spans.push(Span::styled(
            format!("{ICON_PIN} "),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    left_spans.push(Span::styled(display_title, title_style));
    if let Some(m) = mode_tag {
        left_spans.push(Span::styled(
            m,
            Style::default().fg(theme::MOCHA_PEACH).bg(Color::Reset),
        ));
    }
    left_spans.push(Span::styled(" ", theme::base_style()));

    paint_card_top_border(area, buf, left_spans, right_spans);

    if inner.width < (CARD_PAD_TOTAL as u16 + 1) || inner.height == 0 {
        return None;
    }

    let pad_x = inner.x + CARD_PAD_LEFT as u16;
    let content_w = usize::from(inner.width)
        .saturating_sub(CARD_PAD_TOTAL)
        .max(1);
    let content_w_u16 = content_w as u16;

    // Folded 1-line summary card
    if is_folded {
        let summary = folded_summary(note);
        let text = truncate_width(&summary, content_w);
        if is_focused {
            fill_selected_inner_row(inner, inner.y, buf);
            buf.set_line(
                pad_x,
                inner.y,
                &Line::from(Span::styled(text, theme::cursor_row_style())),
                content_w_u16,
            );
        } else {
            buf.set_line(
                pad_x,
                inner.y,
                &Line::from(Span::styled(text, theme::muted_style().bg(Color::Reset))),
                content_w_u16,
            );
        }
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
                pad_x,
                cur_y,
                &Line::from(Span::styled(prefix, theme::heading_style())),
                content_w_u16,
            );
            let pw = prefix.width() as u16;
            let field = Rect::new(pad_x + pw, cur_y, content_w_u16.saturating_sub(pw), 1);
            cursor_pos = input.render(field, buf, true);
            cur_y += 1;
        }
    }

    let attachments_reserve: u16 = if note.attachments.is_empty() { 0 } else { 1 };
    let labels_reserve: u16 = if note.labels.is_empty() { 0 } else { 1 };
    let body_max_y = max_y.saturating_sub(attachments_reserve + labels_reserve);

    match note.kind {
        NoteKind::Note => {
            if let Some(InlineEdit::NoteBody { input, .. }) = active_edit.as_deref_mut() {
                if cur_y < body_max_y {
                    let edit_area = Rect::new(pad_x, cur_y, content_w_u16, body_max_y - cur_y);
                    cursor_pos = input.render(edit_area, buf, true);
                }
            } else if note.body.trim().is_empty() {
                if cur_y < body_max_y {
                    let row_bg = if is_focused {
                        fill_selected_inner_row(inner, cur_y, buf);
                        theme::MOCHA_SURFACE0
                    } else {
                        Color::Reset
                    };
                    buf.set_line(
                        pad_x,
                        cur_y,
                        &Line::from(Span::styled(
                            truncate_width("(empty note — press e to edit)", content_w),
                            theme::dim_style().bg(row_bg),
                        )),
                        content_w_u16,
                    );
                }
            } else {
                let first_body_y = cur_y;
                let unescaped_body = unescape_keep_markdown(&note.body);
                for raw_line in unescaped_body.split('\n') {
                    let is_heading = raw_line.trim_start().starts_with('#');
                    for wrapped in wrap_text_line(raw_line, content_w) {
                        if cur_y >= body_max_y {
                            break;
                        }
                        let highlight_row = is_focused && cur_y == first_body_y;
                        let row_bg = if highlight_row {
                            fill_selected_inner_row(inner, cur_y, buf);
                            theme::MOCHA_SURFACE0
                        } else {
                            Color::Reset
                        };
                        let base = if is_heading {
                            theme::heading_style().bg(row_bg)
                        } else {
                            theme::text_style().bg(row_bg)
                        };
                        let line = style_line_with_links(&wrapped, base, hyperlinks);
                        buf.set_line(pad_x, cur_y, &line, content_w_u16);
                        cur_y += 1;
                    }
                    if cur_y >= body_max_y {
                        break;
                    }
                }
            }
        }
        NoteKind::Checklist => {
            let vis_indices = note.visible_item_indices(hide_completed);
            let hidden_completed = note.items.len().saturating_sub(vis_indices.len());

            let insert_idx = match active_edit.as_deref() {
                Some(InlineEdit::NewChecklistItem { insert_index, .. }) => Some(*insert_index),
                _ => None,
            };

            let item_text_w = content_w.saturating_sub(CHECKBOX_PREFIX_W).max(1);
            let mut inserted_rendered = false;

            for orig_idx in &vis_indices {
                let item = &note.items[*orig_idx];
                if let Some(ins) = insert_idx {
                    if !inserted_rendered && ins <= *orig_idx {
                        if let Some(InlineEdit::NewChecklistItem { input, .. }) =
                            active_edit.as_deref_mut()
                        {
                            if cur_y < body_max_y {
                                cursor_pos = render_inline_item_input(
                                    Rect::new(pad_x, cur_y, content_w_u16, 1),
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
                            Rect::new(pad_x, cur_y, content_w_u16, 1),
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

                let checkbox = if item.checked { "[x] " } else { "[ ] " };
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

                let unescaped_item = unescape_keep_markdown(&item.text);
                let wrapped = wrap_text_line(&unescaped_item, item_text_w);
                for (w_idx, seg) in wrapped.iter().enumerate() {
                    if cur_y >= body_max_y {
                        break;
                    }
                    if item_focused {
                        fill_selected_inner_row(inner, cur_y, buf);
                    }

                    let mut spans: Vec<Span<'static>> = Vec::new();
                    if w_idx == 0 {
                        spans.push(Span::styled(checkbox, checkbox_style));
                    } else {
                        spans.push(Span::styled("    ", Style::default().bg(row_bg)));
                    }
                    let linked = style_spans_with_links(seg, text_style, hyperlinks);
                    spans.extend(linked);
                    buf.set_line(pad_x, cur_y, &Line::from(spans), content_w_u16);
                    cur_y += 1;
                }
            }

            if insert_idx.is_some() && !inserted_rendered && cur_y < body_max_y {
                if let Some(InlineEdit::NewChecklistItem { input, .. }) = active_edit {
                    cursor_pos = render_inline_item_input(
                        Rect::new(pad_x, cur_y, content_w_u16, 1),
                        buf,
                        false,
                        input,
                    );
                    cur_y += 1;
                }
            }

            if vis_indices.is_empty() && insert_idx.is_none() && cur_y < body_max_y {
                let row_bg = if is_focused {
                    fill_selected_inner_row(inner, cur_y, buf);
                    theme::MOCHA_SURFACE0
                } else {
                    Color::Reset
                };
                let empty_msg = if hidden_completed > 0 {
                    "(all items completed — press H to show or o to add)"
                } else {
                    "(empty list — press o to add item)"
                };
                buf.set_line(
                    pad_x,
                    cur_y,
                    &Line::from(Span::styled(
                        truncate_width(empty_msg, content_w),
                        theme::dim_style().bg(row_bg),
                    )),
                    content_w_u16,
                );
                cur_y += 1;
            }

            if hidden_completed > 0 && cur_y < body_max_y {
                let completed_label = if hidden_completed == 1 {
                    "(1 item completed)".to_string()
                } else {
                    format!("({hidden_completed} items completed)")
                };
                buf.set_line(
                    pad_x,
                    cur_y,
                    &Line::from(Span::styled(
                        truncate_width(&completed_label, content_w),
                        theme::muted_style().bg(Color::Reset),
                    )),
                    content_w_u16,
                );
            }
        }
    }

    // Optional attachment indicator pills row (same 2-space inner left / >=1-space right padding)
    let mut footer_row_y = body_max_y;
    if !note.attachments.is_empty() && footer_row_y < max_y {
        let line = build_attachment_line(&note.attachments, content_w);
        buf.set_line(pad_x, footer_row_y, &line, content_w_u16);
        footer_row_y += 1;
    }

    // Optional label tag row at bottom of card (same 2-space inner indent)
    if !note.labels.is_empty() && footer_row_y < max_y {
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
        buf.set_line(pad_x, footer_row_y, &Line::from(tags), content_w_u16);
    }

    cursor_pos
}

fn render_inline_item_input(
    area: Rect,
    buf: &mut Buffer,
    checked: bool,
    input: &mut ViInput,
) -> Option<(u16, u16)> {
    let prefix = if checked { "[x] " } else { "[ ] " };
    let prefix_style = if checked {
        Style::default().fg(theme::MOCHA_GREEN).bg(Color::Reset)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset)
    };
    buf.set_line(
        area.x,
        area.y,
        &Line::from(Span::styled(prefix, prefix_style)),
        area.width,
    );
    let pw = prefix.width() as u16;
    if area.width <= pw {
        return None;
    }
    let field = Rect::new(area.x + pw, area.y, area.width - pw, 1);
    input.render(field, buf, true)
}

/// Group note attachments into compact `(label, accent_color)` pill descriptors.
pub fn format_attachment_pills(attachments: &[AttachmentInfo]) -> Vec<(String, Color)> {
    let mut images = 0usize;
    let mut drawings = 0usize;
    let mut audio = 0usize;
    let mut files = 0usize;

    for att in attachments {
        match att.kind.to_ascii_lowercase().as_str() {
            "image" => images += 1,
            "drawing" => drawings += 1,
            "audio" => audio += 1,
            _ => files += 1,
        }
    }

    let mut pills = Vec::new();
    if images > 0 {
        let noun = if images == 1 { "image" } else { "images" };
        pills.push((format!("{ICON_IMAGE} {images} {noun}"), theme::MOCHA_SKY));
    }
    if drawings > 0 {
        let noun = if drawings == 1 { "drawing" } else { "drawings" };
        pills.push((
            format!("{ICON_DRAWING} {drawings} {noun}"),
            theme::MOCHA_MAUVE,
        ));
    }
    if audio > 0 {
        pills.push((format!("{ICON_AUDIO} {audio} audio"), theme::MOCHA_PEACH));
    }
    if files > 0 {
        let noun = if files == 1 { "file" } else { "files" };
        pills.push((format!("{ICON_FILE} {files} {noun}"), theme::MOCHA_SAPPHIRE));
    }
    pills
}

fn build_attachment_line(attachments: &[AttachmentInfo], max_width: usize) -> Line<'static> {
    let pills = format_attachment_pills(attachments);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;

    for (idx, (label, fg)) in pills.into_iter().enumerate() {
        let text = format!("[{label}]");
        let sep_w = if idx == 0 { 0 } else { 1 };
        let w = text.width();
        if used + sep_w + w > max_width {
            if spans.is_empty() && max_width > 0 {
                spans.push(Span::styled(
                    truncate_width(&text, max_width),
                    Style::default().fg(fg).bg(Color::Reset),
                ));
            }
            break;
        }
        if idx > 0 {
            spans.push(Span::styled(" ", theme::base_style()));
            used += 1;
        }
        spans.push(Span::styled(text, Style::default().fg(fg).bg(Color::Reset)));
        used += w;
    }

    Line::from(spans)
}

fn folded_summary(note: &Note) -> String {
    let base = match note.kind {
        NoteKind::Checklist => {
            let total = note.items.len();
            let unchecked = note.unchecked_count();
            let preview = note
                .ordered_items()
                .first()
                .map(|it| unescape_keep_markdown(&it.text))
                .unwrap_or_else(|| "empty list".to_string());
            format!("{total} items ({unchecked} unchecked) · {preview}")
        }
        NoteKind::Note => {
            let unescaped = unescape_keep_markdown(&note.body);
            let first = unescaped
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("(empty note)");
            first.to_string()
        }
    };
    if note.attachments.is_empty() {
        base
    } else {
        format!("{base} · {ICON_FILE} {}", note.attachments.len())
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
    use std::time::Duration;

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
            attachments: Vec::new(),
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
    fn format_sync_status_handles_syncing_and_relative_durations() {
        let now = Instant::now();
        assert!(format_sync_status(true, 1, None, now).contains("syncing..."));
        assert_eq!(format_sync_status(false, 0, None, now), "not synced");
        assert_eq!(
            format_sync_status(false, 0, Some(now), now),
            "synced: just now"
        );
        assert_eq!(
            format_sync_status(false, 0, Some(now - Duration::from_secs(12)), now),
            "synced: 12s ago"
        );
        assert_eq!(
            format_sync_status(false, 0, Some(now - Duration::from_secs(125)), now),
            "synced: 2m ago"
        );
    }

    #[test]
    fn card_stream_renders_outer_margin_pill_header_blue_focus_surface0_row_and_osc8() {
        let mut text_note = sample_note("n1", "Design Doc", NoteKind::Note);
        text_note.pinned = true;
        text_note.color = NoteColor::Teal;
        text_note.body = "Read https://example.com/spec for details".into();

        let mut list_note = sample_note("n2", "Shopping", NoteKind::Checklist);
        list_note.color = NoteColor::Yellow;
        list_note.items = vec![
            ChecklistItem {
                id: "i1".into(),
                text: "Bread".into(),
                checked: true,
            },
            ChecklistItem {
                id: "i2".into(),
                text: "Milk".into(),
                checked: false,
            },
        ];

        let mut folded_note = sample_note("n3", "Collapsed Note", NoteKind::Note);
        folded_note.body = "First line snippet".into();

        let all_notes = vec![text_note.clone(), list_note.clone(), folded_note.clone()];
        let notes = vec![&text_note, &list_note, &folded_note];
        let mut folded_ids = HashSet::new();
        folded_ids.insert("n3".to_string());

        let stops = build_stream_stops(&notes, &folded_ids, true);
        assert_eq!(stops.len(), 3);
        // Unchecked item `i2` is the stop when hide_completed == true
        assert_eq!(stops[1].item_id.as_deref(), Some("i2"));

        let mut state = StreamViewState::default();
        let mut hyperlinks = HyperlinkRegistry::new();
        let full_area = Rect::new(0, 0, 100, 24);
        let content_area = apply_outer_margin(full_area);
        assert_eq!(content_area.x, 1);
        assert_eq!(content_area.width, 98);

        let mut buf = Buffer::empty(full_area);
        let mut ctx = StreamRenderContext {
            active_tab: NoteTab::All,
            tab_counts: TabCounts::from_notes(&all_notes),
            color_filter: None,
            hide_completed: true,
            folded_ids: &folded_ids,
            visible_notes: &notes,
            stops: &stops,
            syncing: false,
            spinner_tick: 0,
            last_synced_at: Some(Instant::now()),
            state: &mut state,
            hyperlinks: &mut hyperlinks,
        };
        render_stream(content_area, &mut buf, &mut ctx);

        // 1-col outer margins stay untouched & transparent
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(0, 0)].bg, Color::Reset);
        assert_eq!(buf[(99, 1)].symbol(), " ");
        assert_eq!(buf[(99, 1)].bg, Color::Reset);

        // 3-zone header: left icon + title, center Nerd Font pill (MOCHA_BLUE / MOCHA_CRUST), right sync status
        let header_row: String = (0..full_area.width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(header_row.contains(ICON_LIGHTBULB));
        assert!(header_row.contains("keep-dash"));
        assert!(header_row.contains(PILL_LEFT));
        assert!(header_row.contains("1 All (3)"));
        assert!(header_row.contains(PILL_RIGHT));
        assert!(header_row.contains("synced: just now"));

        let pill_x = (0..full_area.width)
            .find(|&x| buf[(x, 0)].symbol() == PILL_LEFT)
            .expect("pill left cap");
        assert_eq!(buf[(pill_x, 0)].fg, theme::MOCHA_BLUE);
        assert_eq!(buf[(pill_x, 0)].bg, Color::Reset);
        assert_eq!(buf[(pill_x + 2, 0)].fg, theme::MOCHA_CRUST);
        assert_eq!(buf[(pill_x + 2, 0)].bg, theme::MOCHA_BLUE);

        // Focused first card (y = 1) has MOCHA_BLUE rounded border and transparent Reset bg
        assert_eq!(buf[(1, 1)].symbol(), "╭");
        assert_eq!(buf[(1, 1)].fg, theme::MOCHA_BLUE);
        assert_eq!(buf[(1, 1)].bg, Color::Reset);

        // Focused first card's body row (y = 2) has full-width MOCHA_SURFACE0 inner highlight
        // while keeping left/right `│` border cells untouched (`Color::Reset`)
        assert_eq!(buf[(1, 2)].symbol(), "│");
        assert_eq!(buf[(1, 2)].bg, Color::Reset);
        assert_eq!(buf[(2, 2)].bg, theme::MOCHA_SURFACE0);
        assert_eq!(buf[(3, 2)].bg, theme::MOCHA_SURFACE0);
        assert_eq!(buf[(4, 2)].symbol(), "R"); // 2-space inner left padding (x=2,3 are spaces)
        assert_eq!(buf[(97, 2)].bg, theme::MOCHA_SURFACE0);
        assert_eq!(buf[(98, 2)].symbol(), "│");
        assert_eq!(buf[(98, 2)].bg, Color::Reset);

        // OSC 8 hyperlink was registered
        assert_eq!(hyperlinks.urls(), &["https://example.com/spec".to_string()]);

        // Unfocused colored checklist card keeps Yellow border, `[ ] ` checkbox, and `(1 item completed)`
        let screen_text: String = (0..full_area.height)
            .map(|y| {
                (0..full_area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen_text.contains("Design Doc"));
        assert!(screen_text.contains("[ ] Milk"));
        assert!(screen_text.contains("(1 item completed)"));
        assert!(screen_text.contains("First line snippet"));
        assert!(screen_text.contains("✓ 1/2"));
    }

    #[test]
    fn cjk_checklist_items_keep_right_border_perfectly_aligned_and_unchecked_first() {
        let mut list = sample_note("cjk1", "Shopping list 購物清單", NoteKind::Checklist);
        list.items = vec![
            ChecklistItem {
                id: "done1".into(),
                text: "已完成項目：有機燕麥奶、全麥吐司、新鮮藍莓與手工起司蛋糕".into(),
                checked: true,
            },
            ChecklistItem {
                id: "todo1".into(),
                text: "待買項目：北海道鮮奶、宇治抹茶粉、京都烘焙咖啡豆、日式醬油".into(),
                checked: false,
            },
        ];

        let notes = vec![&list];
        let folded_ids = HashSet::new();
        let stops = build_stream_stops(&notes, &folded_ids, false);
        // Unchecked item MUST come before checked item in stops
        assert_eq!(stops[0].item_id.as_deref(), Some("todo1"));
        assert_eq!(stops[1].item_id.as_deref(), Some("done1"));

        let mut state = StreamViewState::default();
        let mut hyperlinks = HyperlinkRegistry::new();
        let full_area = Rect::new(0, 0, 50, 16);
        let content_area = apply_outer_margin(full_area);
        let mut buf = Buffer::empty(full_area);

        let mut ctx = StreamRenderContext {
            active_tab: NoteTab::All,
            tab_counts: TabCounts::from_notes(&[list.clone()]),
            color_filter: None,
            hide_completed: false,
            folded_ids: &folded_ids,
            visible_notes: &notes,
            stops: &stops,
            syncing: false,
            spinner_tick: 0,
            last_synced_at: Some(Instant::now()),
            state: &mut state,
            hyperlinks: &mut hyperlinks,
        };
        render_stream(content_area, &mut buf, &mut ctx);

        let left_border_x = content_area.x;
        let right_border_x = content_area.x + content_area.width - 1;

        // Locate top and bottom border rows of the card
        let top_y = 1u16;
        assert_eq!(buf[(left_border_x, top_y)].symbol(), "╭");
        assert_eq!(buf[(right_border_x, top_y)].symbol(), "╮");

        let bot_y = (top_y + 1..full_area.height)
            .find(|&y| buf[(left_border_x, y)].symbol() == "╰")
            .expect("card bottom border");
        assert_eq!(buf[(right_border_x, bot_y)].symbol(), "╯");

        // Every interior row must have straight `│` borders, 2-space left pad, and ≥1-space right pad
        for y in (top_y + 1)..bot_y {
            assert_eq!(buf[(left_border_x, y)].symbol(), "│", "left border row {y}");
            assert_eq!(
                buf[(right_border_x, y)].symbol(),
                "│",
                "right border row {y}"
            );
            assert_eq!(
                buf[(left_border_x + 1, y)].symbol(),
                " ",
                "left pad col 1 row {y}"
            );
            assert_eq!(
                buf[(left_border_x + 2, y)].symbol(),
                " ",
                "left pad col 2 row {y}"
            );
            assert_eq!(
                buf[(right_border_x - 1, y)].symbol(),
                " ",
                "right pad col row {y}"
            );
        }

        // Reconstruct logical text from buffer rows stepping by Unicode cell width
        let read_row = |y: u16| -> String {
            let mut out = String::new();
            let mut x = left_border_x + 3;
            while x < right_border_x - 1 {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            out
        };

        // First interior row must be unchecked `[ ] `, followed later by checked `[x] `
        let first_row = read_row(top_y + 1);
        assert!(
            first_row.starts_with("[ ] 待買項目"),
            "unexpected first row: {first_row:?}"
        );
        let all_rows: Vec<String> = ((top_y + 1)..bot_y).map(read_row).collect();
        let todo_row = all_rows
            .iter()
            .position(|r| r.contains("[ ] 待買項目"))
            .expect("unchecked CJK row");
        let done_row = all_rows
            .iter()
            .position(|r| r.contains("[x] 已完成項目"))
            .expect("checked CJK row");
        assert!(
            todo_row < done_row,
            "unchecked item must render above checked item"
        );

        // Focused unchecked item row has MOCHA_SURFACE0 inner highlight (borders stay Color::Reset)
        assert_eq!(buf[(left_border_x, top_y + 1)].bg, Color::Reset);
        assert_eq!(
            buf[(left_border_x + 1, top_y + 1)].bg,
            theme::MOCHA_SURFACE0
        );
        assert_eq!(
            buf[(right_border_x - 1, top_y + 1)].bg,
            theme::MOCHA_SURFACE0
        );
        assert_eq!(buf[(right_border_x, top_y + 1)].bg, Color::Reset);
    }

    #[test]
    fn attachment_pills_and_keep_markdown_unescaping_preserve_cjk_border_alignment() {
        let mut note = sample_note("att1", "設計筆記 \\- Design \\[v2\\]", NoteKind::Note);
        note.body = "Review \\*bold\\_text\\* and \\- bullet 項目：東京咖啡廳照片".into();
        note.attachments = vec![
            AttachmentInfo {
                id: "a1".into(),
                mime_type: "image/jpeg".into(),
                kind: "image".into(),
                title: None,
            },
            AttachmentInfo {
                id: "a2".into(),
                mime_type: "image/png".into(),
                kind: "image".into(),
                title: None,
            },
            AttachmentInfo {
                id: "a3".into(),
                mime_type: "audio/3gpp".into(),
                kind: "audio".into(),
                title: Some("Voice".into()),
            },
            AttachmentInfo {
                id: "a4".into(),
                mime_type: "image/png".into(),
                kind: "drawing".into(),
                title: None,
            },
        ];

        let pills = format_attachment_pills(&note.attachments);
        assert_eq!(pills.len(), 3);
        assert!(pills[0].0.contains("2 images"));
        assert!(pills[1].0.contains("1 drawing"));
        assert!(pills[2].0.contains("1 audio"));

        let notes = vec![&note];
        let folded_ids = HashSet::new();
        let stops = build_stream_stops(&notes, &folded_ids, true);

        let mut state = StreamViewState::default();
        let mut hyperlinks = HyperlinkRegistry::new();
        let full_area = Rect::new(0, 0, 64, 14);
        let content_area = apply_outer_margin(full_area);
        let mut buf = Buffer::empty(full_area);

        let mut ctx = StreamRenderContext {
            active_tab: NoteTab::All,
            tab_counts: TabCounts::from_notes(&[note.clone()]),
            color_filter: None,
            hide_completed: true,
            folded_ids: &folded_ids,
            visible_notes: &notes,
            stops: &stops,
            syncing: false,
            spinner_tick: 0,
            last_synced_at: Some(Instant::now()),
            state: &mut state,
            hyperlinks: &mut hyperlinks,
        };
        render_stream(content_area, &mut buf, &mut ctx);

        let left_x = content_area.x;
        let right_x = content_area.x + content_area.width - 1;
        let top_y = 1u16;
        let bot_y = (top_y + 1..full_area.height)
            .find(|&y| buf[(left_x, y)].symbol() == "╰")
            .expect("bottom border");

        for y in (top_y + 1)..bot_y {
            assert_eq!(buf[(left_x, y)].symbol(), "│");
            assert_eq!(buf[(right_x, y)].symbol(), "│");
            assert_eq!(buf[(left_x + 1, y)].symbol(), " ");
            assert_eq!(buf[(left_x + 2, y)].symbol(), " ");
            assert_eq!(buf[(right_x - 1, y)].symbol(), " ");
        }

        let screen: String = (top_y..=bot_y)
            .map(|y| {
                let mut row = String::new();
                let mut x = left_x;
                while x <= right_x {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n");

        // Unescaped Keep Markdown punctuation appears cleanly without backslashes
        assert!(screen.contains("設計筆記 - Design [v2]"));
        assert!(screen.contains("Review *bold_text* and - bullet"));
        assert!(!screen.contains("\\-"));
        assert!(!screen.contains("\\["));
        // Attachment pills appear cleanly
        assert!(screen.contains("2 images"));
        assert!(screen.contains("1 drawing"));
        assert!(screen.contains("1 audio"));
    }
}
