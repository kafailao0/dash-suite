//! Screen 2 — Full-Width Thread Detail with collapsible messages, rich blocks,
//! box-drawn pannable tables, OSC 8 hyperlinks, Calendar/Docs/Draft/Attachment cards.

use std::collections::{HashMap, HashSet};

use chrono::Local;
use dash_ui::footer::{KeyHint, SPINNER_FRAMES};
use dash_ui::modals::LinkItem;
use dash_ui::terminal::{compute_image_cell_size, HyperlinkRegistry, KittyPlacement};
use dash_ui::theme;
use dash_ui::vi_input::ViInput;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ai::ThreadAiSummaryState;
use crate::docs_card::{parse_docs_card, DocsCommentCard};
use crate::gmail::{AttachmentMeta, Label, Message, Thread};
use crate::ics::{
    is_calendar_event_ended, parse_calendar_notification, CalendarEventKind, IcsEvent, PartStat,
};
use crate::parse::{
    highlight_code_line, parse_message_body, CodeTokenKind, ContentBlock, DataTable, ParsedMessage,
    StyledSpan,
};
use crate::ui::{
    format_bytes, format_full_timestamp, powerline_pill, truncate_width, user_label_names,
};

/// Cached parsed representation of a single Gmail message.
#[derive(Debug, Clone)]
pub struct ParsedMsgCache {
    pub parsed: ParsedMessage,
    pub ics: Option<IcsEvent>,
    pub docs: Option<DocsCommentCard>,
    pub attachments: Vec<AttachmentMeta>,
    pub plain_text: String,
}

impl ParsedMsgCache {
    pub fn from_message(msg: &Message) -> Self {
        let bodies = msg.extract_bodies();
        let parsed = parse_message_body(bodies.html.as_deref(), bodies.plain.as_deref());
        let ics = parse_calendar_notification(
            msg.subject(),
            bodies.html.as_deref(),
            bodies.plain.as_deref(),
            bodies.calendar_ics.as_deref(),
        );
        let docs = parse_docs_card(
            msg.from(),
            msg.subject(),
            bodies.html.as_deref(),
            bodies.plain.as_deref(),
        );
        let plain_text = bodies.plain.unwrap_or_else(|| msg.snippet.clone());
        Self {
            parsed,
            ics,
            docs,
            attachments: bodies.attachments,
            plain_text,
        }
    }
}

/// Interactive state for Screen 2 (Thread Detail).
#[derive(Debug, Clone, Default)]
pub struct ThreadViewState {
    pub thread_id: String,
    pub scroll: usize,
    pub total_lines: usize,
    pub viewport_height: usize,
    pub focused_msg: usize,
    pub expanded_msgs: HashSet<usize>,
    pub expanded_quotes: HashSet<usize>,
    pub table_pan: usize,
    pub has_wide_table: bool,
    pub msg_line_offsets: Vec<usize>,
    pub find_active: bool,
    pub find_input: ViInput,
    pub find_query: String,
    pub find_match_lines: Vec<usize>,
    pub find_match_idx: usize,
    pub ai_summary: Option<ThreadAiSummaryState>,
}

impl ThreadViewState {
    pub fn open_thread(&mut self, thread: &Thread) {
        self.thread_id = thread.id.clone();
        self.scroll = 0;
        self.total_lines = 0;
        self.table_pan = 0;
        self.has_wide_table = false;
        self.expanded_msgs.clear();
        self.expanded_quotes.clear();
        self.msg_line_offsets.clear();
        self.find_active = false;
        self.find_input = ViInput::single_line().with_placeholder("Find in thread...");
        self.find_query.clear();
        self.find_match_lines.clear();
        self.find_match_idx = 0;

        let last_idx = thread.messages.len().saturating_sub(1);
        for (i, msg) in thread.messages.iter().enumerate() {
            // Unread and latest messages expand; older read messages collapse
            if msg.is_unread() || i == last_idx || msg.is_draft() {
                self.expanded_msgs.insert(i);
            }
        }
        // Focus first unread message, or latest message
        self.focused_msg = thread
            .messages
            .iter()
            .position(Message::is_unread)
            .unwrap_or(last_idx);
    }

    pub fn toggle_focused_message(&mut self) {
        if self.expanded_msgs.contains(&self.focused_msg) {
            self.expanded_msgs.remove(&self.focused_msg);
        } else {
            self.expanded_msgs.insert(self.focused_msg);
        }
    }

    pub fn toggle_all_messages(&mut self, count: usize) {
        if self.expanded_msgs.len() >= count {
            self.expanded_msgs.clear();
            if count > 0 {
                self.expanded_msgs.insert(count - 1);
            }
        } else {
            for i in 0..count {
                self.expanded_msgs.insert(i);
            }
        }
    }

    pub fn toggle_focused_quote(&mut self) {
        if self.expanded_quotes.contains(&self.focused_msg) {
            self.expanded_quotes.remove(&self.focused_msg);
        } else {
            self.expanded_quotes.insert(self.focused_msg);
        }
    }

    pub fn jump_to_message(&mut self, idx: usize) {
        self.focused_msg = idx;
        if let Some(&line) = self.msg_line_offsets.get(idx) {
            self.scroll = line;
        }
    }

    pub fn scroll_max(&self) -> usize {
        self.total_lines.saturating_sub(self.viewport_height)
    }

    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = (self.scroll + n).min(self.scroll_max());
    }

    pub fn scroll_up(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    pub fn scroll_percent(&self) -> u16 {
        let max = self.scroll_max();
        (self.scroll.min(max) * 100)
            .checked_div(max)
            .map_or(100, |p| p as u16)
    }
}

/// Extract all deduplicated links from a thread for `O` LinkPickerModal.
pub fn collect_thread_links(
    thread: &Thread,
    cache: &HashMap<String, ParsedMsgCache>,
) -> Vec<LinkItem> {
    let mut osc8_links = Vec::new();
    let mut combined_text = String::new();

    for msg in &thread.messages {
        if let Some(parsed) = cache.get(&msg.id) {
            for l in &parsed.parsed.links {
                osc8_links.push(LinkItem::new(l.label.clone(), l.url.clone()));
            }
            if let Some(ref ev) = parsed.ics {
                if let Some(ref conf) = ev.conference_url {
                    osc8_links.push(LinkItem::new("Join Meeting", conf.clone()));
                }
                if let Some(ref cal_url) = ev.calendar_url {
                    osc8_links.push(LinkItem::new("Open in Google Calendar", cal_url.clone()));
                }
            }
            if let Some(ref doc) = parsed.docs {
                osc8_links.push(LinkItem::new(doc.doc_title.clone(), doc.doc_url.clone()));
            }
            combined_text.push_str(&parsed.plain_text);
            combined_text.push('\n');
        } else {
            combined_text.push_str(&msg.snippet);
            combined_text.push('\n');
        }
    }

    dash_ui::modals::LinkPickerModal::extract_links(&combined_text, &osc8_links)
}

/// Context-sensitive footer hints for Screen 2 (Thread Detail).
#[allow(clippy::too_many_arguments)]
pub fn thread_footer_hints(
    focused_is_draft: bool,
    focused_has_ics: bool,
    focused_has_docs: bool,
    focused_has_attachments: bool,
    has_wide_table: bool,
    can_undo: bool,
    has_find: bool,
) -> Vec<KeyHint> {
    vec![
        KeyHint::enabled("Esc", "Inbox"),
        KeyHint::enabled("j/k", "Scroll"),
        KeyHint::enabled("n/p", if has_find { "Match" } else { "Msg" }),
        KeyHint::new(
            "r",
            if focused_has_docs {
                "Reply Doc"
            } else {
                "Reply"
            },
            !focused_is_draft,
        ),
        KeyHint::new("a", "Reply All", !focused_is_draft),
        KeyHint::new("f", "Forward", !focused_is_draft),
        KeyHint::new("e", "Edit Draft", focused_is_draft),
        KeyHint::new("v", "Editor", focused_is_draft),
        KeyHint::new("S", "Send Draft", focused_is_draft),
        KeyHint::new("D", "Discard", focused_is_draft),
        KeyHint::new("Y/M/N", "RSVP", focused_has_ics),
        KeyHint::new("K", "cal-dash", focused_has_ics),
        KeyHint::new("D", "Resolve", focused_has_docs && !focused_is_draft),
        KeyHint::new("i", "Preview", focused_has_attachments),
        KeyHint::new("h/l", "Pan Table", has_wide_table),
        KeyHint::enabled("↵/E", "Fold Msg"),
        KeyHint::enabled("Z", "Quotes"),
        KeyHint::enabled("A", "Archive"),
        KeyHint::enabled("c", "Category"),
        KeyHint::enabled("C", "Labels"),
        KeyHint::new("U", "Undo", can_undo),
        KeyHint::enabled("[/]", "Width"),
        KeyHint::enabled("q", "✦ AI"),
        KeyHint::enabled("O", "Links"),
    ]
}

/// Metadata for an inline image tracked by the application for Kitty rendering.
#[derive(Debug, Clone, Copy)]
pub struct InlineImageMeta {
    pub kitty_id: Option<u32>,
    pub width_px: u32,
    pub height_px: u32,
    pub is_loading: bool,
}

#[derive(Debug, Clone, Copy)]
struct PendingImageSlot {
    kitty_id: u32,
    start_line: usize,
    rows: u16,
    cols: u16,
    x_offset: u16,
    height_px: u32,
}

pub struct ThreadRenderContext<'a> {
    pub thread: &'a Thread,
    pub labels: &'a [Label],
    pub reading_width: u16,
    pub syncing: bool,
    pub spinner_tick: usize,
    pub parsed_cache: &'a HashMap<String, ParsedMsgCache>,
    pub inline_images: &'a HashMap<String, InlineImageMeta>,
    pub cell_px: (u16, u16),
    pub hyperlinks: &'a mut HyperlinkRegistry,
    pub state: &'a mut ThreadViewState,
}

/// Render Screen 2 (Thread Detail) into `area`.
/// Returns `(optional_cursor_pos, visible_kitty_placements)`.
pub fn render_thread(
    area: Rect,
    buf: &mut Buffer,
    ctx: &mut ThreadRenderContext<'_>,
) -> (Option<(u16, u16)>, Vec<KittyPlacement>) {
    if area.width == 0 || area.height == 0 {
        return (None, Vec::new());
    }

    // Clear area
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    let find_h = if ctx.state.find_active { 1 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(find_h),
            Constraint::Min(1),
        ])
        .split(area);

    let body_area = chunks[2];
    ctx.state.viewport_height = usize::from(body_area.height);

    // Left-align reading column with a clean 1-cell margin (eliminates fake empty left sidebar on wide terminals)
    let body_width = usize::from(ctx.reading_width.min(body_area.width.saturating_sub(4))).max(24);
    let left_pad = 1usize;

    // Auto-expand any collapsed message that matches the active `/` find query
    let find_needle = ctx.state.find_query.trim().to_ascii_lowercase();
    if !find_needle.is_empty() {
        for (idx, msg) in ctx.thread.messages.iter().enumerate() {
            if ctx.state.expanded_msgs.contains(&idx) {
                continue;
            }
            let header_hit = msg.from().to_ascii_lowercase().contains(&find_needle)
                || msg.subject().to_ascii_lowercase().contains(&find_needle)
                || msg.snippet.to_ascii_lowercase().contains(&find_needle);
            let body_hit = ctx
                .parsed_cache
                .get(&msg.id)
                .is_some_and(|c| c.plain_text.to_ascii_lowercase().contains(&find_needle));
            if header_hit || body_hit {
                ctx.state.expanded_msgs.insert(idx);
            }
        }
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut pending_images: Vec<PendingImageSlot> = Vec::new();
    let mut msg_offsets: Vec<usize> = Vec::with_capacity(ctx.thread.messages.len());
    let mut has_wide_table = false;
    let now = Local::now();

    // Render optional inline `✦ AI Summary` card at the top of ThreadPage
    if let Some(ref summary_state) = ctx.state.ai_summary {
        let latest_id = ctx
            .thread
            .latest_message()
            .map(|m| m.id.as_str())
            .unwrap_or("");
        push_ai_summary_card(
            &mut lines,
            summary_state,
            latest_id,
            body_width,
            ctx.spinner_tick,
        );
    }

    for (idx, msg) in ctx.thread.messages.iter().enumerate() {
        msg_offsets.push(lines.len());
        let is_focused = idx == ctx.state.focused_msg;
        let is_expanded = ctx.state.expanded_msgs.contains(&idx);
        let is_draft = msg.is_draft();
        let rail = if is_focused { " ┃ " } else { " │ " };
        let rail_style = if is_draft {
            Style::default()
                .fg(if is_focused {
                    theme::MOCHA_YELLOW
                } else {
                    theme::MOCHA_DRAFT_MUTED_GOLD
                })
                .bg(Color::Reset)
        } else if is_focused {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_SURFACE2).bg(Color::Reset)
        };

        let ts = msg
            .internal_date_ms()
            .map(|ms| format_full_timestamp(ms, now))
            .unwrap_or_else(|| msg.date_header().to_string());

        // Transparent Color::Reset bg on regular message headers (even when focused!);
        // warm amber draft tint for draft bubbles.
        let header_bg = if is_draft {
            if is_focused {
                theme::TINT_DRAFT_FOCUSED_BG
            } else {
                theme::TINT_DRAFT_UNFOCUSED_BG
            }
        } else {
            Color::Reset
        };
        let msg_num = idx + 1;
        let star_suffix = if msg.is_starred() { " ★" } else { "" };

        if !is_expanded {
            // 1-line collapsed summary card (transparent bg)
            let marker = format!(" ▸ #{msg_num}  ");
            let marker_style = if is_focused {
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(header_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::MOCHA_OVERLAY0).bg(header_bg)
            };
            let sender = truncate_width(msg.from(), 26);
            let right_w = ts.width() + star_suffix.width() + 2;
            let snip_max = body_width.saturating_sub(marker.width() + sender.width() + right_w + 5);
            let snip = truncate_width(&msg.snippet, snip_max);
            let left_w = marker.width() + sender.width() + 3 + snip.width();
            let pad = body_width.saturating_sub(left_w + right_w);
            let mut spans = vec![
                Span::styled(rail, rail_style),
                Span::styled(marker, marker_style),
                Span::styled(
                    sender,
                    Style::default()
                        .fg(theme::MOCHA_TEXT)
                        .bg(header_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    " — ",
                    Style::default().fg(theme::MOCHA_OVERLAY0).bg(header_bg),
                ),
                Span::styled(
                    snip,
                    Style::default().fg(theme::MOCHA_SUBTEXT0).bg(header_bg),
                ),
                Span::styled(" ".repeat(pad.max(2)), Style::default().bg(header_bg)),
                Span::styled(ts, Style::default().fg(theme::MOCHA_OVERLAY0).bg(header_bg)),
            ];
            if !star_suffix.is_empty() {
                spans.push(Span::styled(
                    star_suffix,
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .bg(header_bg)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(spans));
            lines.push(Line::default());
            continue;
        }

        // Expanded message header (transparent bg for normal messages, warm draft tint for drafts)
        let marker = format!(" ▾ #{msg_num}  ");
        let marker_style = if is_draft {
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD)
        } else if is_focused {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(header_bg)
        };

        let mut hdr_spans = vec![
            Span::styled(rail, rail_style),
            Span::styled(marker.clone(), marker_style),
        ];
        if is_draft {
            hdr_spans.extend(powerline_pill(
                "󰙏 Draft",
                theme::MOCHA_CRUST,
                theme::MOCHA_YELLOW,
            ));
            hdr_spans.push(Span::styled("  ", Style::default().bg(header_bg)));
        }
        let right_w = ts.width() + star_suffix.width() + 2;
        let sender_max =
            body_width.saturating_sub(marker.width() + right_w + if is_draft { 14 } else { 4 });
        let sender = truncate_width(msg.from(), sender_max);
        hdr_spans.push(Span::styled(
            sender.clone(),
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .bg(header_bg)
                .add_modifier(Modifier::BOLD),
        ));
        if msg.is_unread() {
            hdr_spans.push(Span::styled(
                "  ",
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(header_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let used_left: usize = hdr_spans.iter().skip(1).map(|s| s.content.width()).sum();
        let pad = body_width.saturating_sub(used_left + right_w);
        hdr_spans.push(Span::styled(
            " ".repeat(pad.max(2)),
            Style::default().bg(header_bg),
        ));
        hdr_spans.push(Span::styled(
            ts,
            Style::default().fg(theme::MOCHA_OVERLAY0).bg(header_bg),
        ));
        if !star_suffix.is_empty() {
            hdr_spans.push(Span::styled(
                star_suffix,
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .bg(header_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(hdr_spans));

        if !msg.to().is_empty() {
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled("  To: ", theme::muted_style().bg(header_bg)),
                Span::styled(
                    truncate_width(msg.to(), body_width.saturating_sub(8)),
                    theme::subtext_style().bg(header_bg),
                ),
            ]));
        }
        if !msg.cc().is_empty() {
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled("  Cc: ", theme::muted_style().bg(header_bg)),
                Span::styled(
                    truncate_width(msg.cc(), body_width.saturating_sub(8)),
                    theme::subtext_style().bg(header_bg),
                ),
            ]));
        }

        if is_draft {
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled(
                    "  [e] Edit inline  [v] Editor  [S] Send draft  [D] Discard draft",
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .bg(header_bg)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        }

        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled(
                "─".repeat(body_width.saturating_sub(2)),
                theme::border_style(),
            ),
        ]));

        if let Some(cached) = ctx.parsed_cache.get(&msg.id) {
            // Calendar Invite Card
            if let Some(ref ev) = cached.ics {
                render_ics_card(&mut lines, ev, rail, rail_style, body_width, ctx.hyperlinks);
            }

            // Google Docs Comment Card
            if let Some(ref doc) = cached.docs {
                render_docs_card(
                    &mut lines,
                    doc,
                    rail,
                    rail_style,
                    body_width,
                    ctx.hyperlinks,
                );
            }

            // Rich body blocks (with clean fallback so opened emails never render as a blank void)
            let show_quotes = ctx.state.expanded_quotes.contains(&idx);
            if cached.parsed.blocks.is_empty() && cached.ics.is_none() && cached.docs.is_none() {
                let fallback_text = if !cached.plain_text.trim().is_empty() {
                    cached.plain_text.trim()
                } else {
                    msg.snippet.trim()
                };
                if !fallback_text.is_empty() {
                    for para in fallback_text.lines() {
                        if para.trim().is_empty() {
                            lines.push(Line::from(Span::styled(rail, rail_style)));
                        } else {
                            for wl in wrap_plain(para, body_width.saturating_sub(2)) {
                                lines.push(Line::from(vec![
                                    Span::styled(rail, rail_style),
                                    Span::styled(wl, theme::text_style()),
                                ]));
                            }
                        }
                    }
                    lines.push(Line::from(Span::styled(rail, rail_style)));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled(rail, rail_style),
                        Span::styled(
                            "[No text content — press O to inspect links or i to preview attachments]",
                            theme::muted_style().add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                    lines.push(Line::from(Span::styled(rail, rail_style)));
                }
            } else {
                for block in &cached.parsed.blocks {
                    let wide = render_content_block(
                        &mut lines,
                        &mut pending_images,
                        block,
                        rail,
                        rail_style,
                        body_width,
                        left_pad,
                        show_quotes,
                        ctx.state.table_pan,
                        ctx.inline_images,
                        ctx.cell_px,
                        ctx.hyperlinks,
                        0,
                    );
                    if wide {
                        has_wide_table = true;
                    }
                }
            }

            // Attachment / Image Card
            if !cached.attachments.is_empty() {
                render_attachments_card(
                    &mut lines,
                    &cached.attachments,
                    rail,
                    rail_style,
                    body_width,
                );
            }
        } else {
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled(msg.snippet.clone(), theme::text_style()),
            ]));
        }

        lines.push(Line::default());
    }

    // Highlight find-in-thread matches
    let mut match_lines = Vec::new();
    let needle = ctx.state.find_query.to_ascii_lowercase();
    if !needle.is_empty() {
        for (line_idx, line) in lines.iter_mut().enumerate() {
            let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            if plain.to_ascii_lowercase().contains(&needle) {
                match_lines.push(line_idx);
                for span in &mut line.spans {
                    span.style = span.style.bg(theme::TINT_HIGHLIGHT_BG);
                }
            }
        }
    }

    ctx.state.msg_line_offsets = msg_offsets;
    ctx.state.has_wide_table = has_wide_table;
    ctx.state.total_lines = lines.len();
    ctx.state.find_match_lines = match_lines;
    if ctx.state.scroll > ctx.state.scroll_max() {
        ctx.state.scroll = ctx.state.scroll_max();
    }

    // Render sticky header (now that scroll_percent is up to date)
    render_sticky_header(chunks[0], buf, ctx);

    // Render optional find bar
    let mut cursor_pos = None;
    if ctx.state.find_active {
        let fbar = chunks[1];
        let prompt = " Find: ";
        buf.set_line(
            fbar.x,
            fbar.y,
            &Line::from(Span::styled(prompt, theme::key_hint_style())),
            prompt.len() as u16,
        );
        let match_info = if ctx.state.find_match_lines.is_empty() {
            String::new()
        } else {
            format!(
                " [{}/{}] ",
                ctx.state.find_match_idx + 1,
                ctx.state.find_match_lines.len()
            )
        };
        let info_w = match_info.len() as u16;
        let input_area = Rect::new(
            fbar.x + prompt.len() as u16,
            fbar.y,
            fbar.width.saturating_sub(prompt.len() as u16 + info_w),
            1,
        );
        cursor_pos = ctx.state.find_input.render(input_area, buf, true);
        if info_w > 0 {
            buf.set_line(
                fbar.x + fbar.width.saturating_sub(info_w),
                fbar.y,
                &Line::from(Span::styled(match_info, theme::info_style())),
                info_w,
            );
        }
    }

    // Render visible lines into body_area
    let start_x = body_area.x + left_pad as u16;
    let max_w = body_area.width.saturating_sub(left_pad as u16);
    for (row, line) in lines
        .iter()
        .skip(ctx.state.scroll)
        .take(usize::from(body_area.height))
        .enumerate()
    {
        buf.set_line(start_x, body_area.y + row as u16, line, max_w);
    }

    // Compute visible Kitty image placements with viewport top/bottom clipping & pixel crop
    let mut placements = Vec::new();
    let view_top = ctx.state.scroll;
    let view_bot = ctx.state.scroll + usize::from(body_area.height);
    for slot in pending_images {
        let img_top = slot.start_line;
        let img_bot = slot.start_line + usize::from(slot.rows);
        if img_bot <= view_top || img_top >= view_bot {
            continue;
        }
        let vis_top = img_top.max(view_top);
        let vis_bot = img_bot.min(view_bot);
        let vis_rows = (vis_bot - vis_top) as u16;
        if vis_rows == 0 {
            continue;
        }
        let screen_row = body_area.y + (vis_top - view_top) as u16;
        let screen_col = body_area.x + slot.x_offset;
        let (src_y, src_h) = if vis_rows < slot.rows {
            let total_rows = u64::from(slot.rows).max(1);
            let top_clipped = (vis_top - img_top) as u64;
            let sy = ((top_clipped * u64::from(slot.height_px)) / total_rows) as u32;
            let sh =
                (((u64::from(vis_rows) * u64::from(slot.height_px)) / total_rows).max(1)) as u32;
            let clamped_h = sh.min(slot.height_px.saturating_sub(sy)).max(1);
            (sy, clamped_h)
        } else {
            (0, 0)
        };
        placements.push(KittyPlacement {
            image_id: slot.kitty_id,
            col: screen_col,
            row: screen_row,
            cols: slot.cols,
            rows: vis_rows,
            src_y,
            src_h,
        });
    }

    (cursor_pos, placements)
}

fn push_ai_summary_card(
    lines: &mut Vec<Line<'static>>,
    state: &ThreadAiSummaryState,
    latest_msg_id: &str,
    body_width: usize,
    spinner_tick: usize,
) {
    let border_st = Style::default().fg(theme::MOCHA_MAUVE).bg(Color::Reset);
    let title_st = Style::default()
        .fg(theme::MOCHA_MAUVE)
        .bg(Color::Reset)
        .add_modifier(Modifier::BOLD);
    let outer_w = body_width.max(30);
    let inner_w = outer_w.saturating_sub(4).max(16);

    if let ThreadAiSummaryState::Ready {
        collapsed: true, ..
    } = state
    {
        let stale = if state.is_stale(latest_msg_id) {
            " · stale (qS refresh)"
        } else {
            ""
        };
        lines.push(Line::from(vec![
            Span::styled("  ▸ ", border_st),
            Span::styled("✦ AI Summary", title_st),
            Span::styled(format!("  (qs expand{stale})"), theme::dim_style()),
        ]));
        lines.push(Line::default());
        return;
    }

    let badge = match state {
        ThreadAiSummaryState::Loading { .. } => {
            let spin = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
            format!(" {spin} summarizing... ")
        }
        ThreadAiSummaryState::Ready { .. } if state.is_stale(latest_msg_id) => {
            " stale (qs refresh) ".to_string()
        }
        ThreadAiSummaryState::Ready { .. } => " qs hide · qS refresh ".to_string(),
        ThreadAiSummaryState::Error { .. } => " error (qs retry) ".to_string(),
    };
    let head_lbl = " ✦ AI Summary ";
    let used = 2 + head_lbl.width() + badge.width() + 2;
    let dashes = outer_w.saturating_sub(used);
    lines.push(Line::from(vec![
        Span::styled(" ╭─", border_st),
        Span::styled(head_lbl, title_st),
        Span::styled("─".repeat(dashes), border_st),
        Span::styled(badge, theme::dim_style()),
        Span::styled("─╮", border_st),
    ]));

    let push_row = |out: &mut Vec<Line<'static>>, content: Vec<Span<'static>>| {
        let used_w: usize = content.iter().map(|s| s.content.width()).sum();
        let pad = inner_w.saturating_sub(used_w);
        let mut row = vec![Span::styled(" │ ", border_st)];
        row.extend(content);
        if pad > 0 {
            row.push(Span::raw(" ".repeat(pad)));
        }
        row.push(Span::styled(" │", border_st));
        out.push(Line::from(row));
    };

    match state {
        ThreadAiSummaryState::Loading { .. } => {
            let spin = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
            push_row(
                lines,
                vec![Span::styled(
                    format!("{spin} Analyzing thread with agy..."),
                    theme::subtext_style(),
                )],
            );
        }
        ThreadAiSummaryState::Error { message, .. } => {
            for wrapped in wrap_plain_words(message, inner_w) {
                push_row(lines, vec![Span::styled(wrapped, theme::error_style())]);
            }
        }
        ThreadAiSummaryState::Ready { summary, .. } => {
            let sections: [(&str, &[String], Style); 3] = [
                ("TL;DR", &summary.tldr, theme::text_style()),
                (
                    "For You",
                    &summary.for_you,
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                ),
                ("Next Steps", &summary.next_steps, theme::subtext_style()),
            ];
            let mut printed_any = false;
            for (heading, bullets, b_style) in sections {
                if bullets.is_empty() {
                    continue;
                }
                if printed_any {
                    push_row(lines, vec![]);
                }
                printed_any = true;
                push_row(
                    lines,
                    vec![Span::styled(
                        heading.to_string(),
                        Style::default()
                            .fg(if heading == "For You" {
                                theme::MOCHA_YELLOW
                            } else {
                                theme::MOCHA_MAUVE
                            })
                            .add_modifier(Modifier::BOLD),
                    )],
                );
                for bullet in bullets {
                    let wrapped = wrap_plain_words(bullet, inner_w.saturating_sub(2).max(8));
                    for (i, seg) in wrapped.into_iter().enumerate() {
                        let prefix = if i == 0 { "• " } else { "  " };
                        push_row(
                            lines,
                            vec![Span::styled(prefix, border_st), Span::styled(seg, b_style)],
                        );
                    }
                }
            }
            if !printed_any {
                push_row(
                    lines,
                    vec![Span::styled(
                        "No summary points returned.",
                        theme::dim_style(),
                    )],
                );
            }
        }
    }

    lines.push(Line::from(Span::styled(
        format!(" ╰{}╯", "─".repeat(outer_w.saturating_sub(2))),
        border_st,
    )));
    lines.push(Line::default());
}

fn wrap_plain_words(text: &str, max_width: usize) -> Vec<String> {
    let w = max_width.max(8);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for word in text.split_whitespace() {
        let ww = word.width();
        if cur_w > 0 && cur_w + 1 + ww > w {
            out.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        if cur_w > 0 {
            cur.push(' ');
            cur_w += 1;
        }
        if ww <= w {
            cur.push_str(word);
            cur_w += ww;
        } else {
            for ch in word.chars() {
                let cw = ch.width().unwrap_or(1);
                if cur_w + cw > w && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn render_sticky_header(area: Rect, buf: &mut Buffer, ctx: &ThreadRenderContext<'_>) {
    // Single-row transparent top header bar
    for x in area.x..area.x + area.width {
        buf[(x, area.y)]
            .set_symbol(" ")
            .set_style(theme::base_style());
    }

    let msg_count = ctx.thread.messages.len();
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if ctx.syncing {
        let frame = SPINNER_FRAMES[ctx.spinner_tick % SPINNER_FRAMES.len()];
        right_spans.push(Span::styled(
            format!("{frame} "),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if msg_count > 1 {
        right_spans.push(Span::styled(
            format!(
                "Msg {} of {} ",
                (ctx.state.focused_msg + 1).min(msg_count),
                msg_count
            ),
            Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset),
        ));
    }
    let right_line = Line::from(right_spans);
    let right_w = right_line.width() as u16;

    let mut left_spans: Vec<Span<'static>> = vec![
        Span::styled(
            " 󰁍 ",
            Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset),
        ),
        Span::styled(
            "Esc",
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " Back   ",
            Style::default().fg(theme::MOCHA_SUBTEXT0).bg(Color::Reset),
        ),
    ];

    if ctx.thread.has_draft() {
        left_spans.extend(powerline_pill(
            "Draft",
            theme::MOCHA_CRUST,
            theme::MOCHA_YELLOW,
        ));
        left_spans.push(Span::raw(" "));
    }
    if ctx.thread.is_starred() {
        left_spans.push(Span::styled(
            " ",
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
        ));
    }
    for lbl in user_label_names(ctx.thread, ctx.labels, 2) {
        left_spans.extend(powerline_pill(
            truncate_width(&lbl, 14),
            theme::MOCHA_TEXT,
            theme::MOCHA_SURFACE1,
        ));
        left_spans.push(Span::raw(" "));
    }

    let prefix_w: usize = left_spans.iter().map(|s| s.content.width()).sum();
    let subj_max = usize::from(area.width).saturating_sub(prefix_w + usize::from(right_w) + 2);
    left_spans.push(Span::styled(
        truncate_width(ctx.thread.subject(), subj_max),
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD),
    ));

    buf.set_line(
        area.x,
        area.y,
        &Line::from(left_spans),
        area.width.saturating_sub(right_w),
    );
    if right_w > 0 && right_w <= area.width {
        buf.set_line(area.x + area.width - right_w, area.y, &right_line, right_w);
    }
}

fn render_ics_card(
    lines: &mut Vec<Line<'static>>,
    ev: &IcsEvent,
    rail: &'static str,
    rail_style: Style,
    width: usize,
    hyperlinks: &mut HyperlinkRegistry,
) {
    let ended = is_calendar_event_ended(ev, Local::now());
    let (kind_label, base_accent) = match ev.kind {
        CalendarEventKind::Invite => ("Calendar Invite", theme::MOCHA_SAPPHIRE),
        CalendarEventKind::Updated => ("Updated Event", theme::MOCHA_YELLOW),
        CalendarEventKind::Canceled => ("Canceled Event", theme::MOCHA_RED),
    };
    let accent = if ended {
        theme::MOCHA_OVERLAY0
    } else {
        base_accent
    };
    let border_style = Style::default().fg(accent);
    let text_style = if ended {
        theme::muted_style()
    } else {
        theme::text_style()
    };
    let sub_style = if ended {
        theme::dim_style()
    } else {
        theme::subtext_style()
    };
    let card_bg = if ended {
        Color::Reset
    } else {
        theme::TINT_QUOTE_BG
    };

    let title_text = if ended {
        format!(" {kind_label} (Ended) ")
    } else {
        format!(" {kind_label} ")
    };
    let inner_w = width.saturating_sub(6);
    let border_top = format!(
        "╭─{}{}╮",
        title_text,
        "─".repeat(inner_w.saturating_sub(title_text.width() + 1))
    );
    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled(border_top, border_style),
    ]));

    let mut summary_style = Style::default()
        .fg(if ended {
            theme::MOCHA_OVERLAY1
        } else {
            theme::MOCHA_TEXT
        })
        .bg(card_bg)
        .add_modifier(Modifier::BOLD);
    if ev.kind == CalendarEventKind::Canceled {
        summary_style = summary_style.add_modifier(Modifier::CROSSED_OUT);
    }

    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled("│ ", border_style),
        Span::styled(truncate_width(&ev.summary, inner_w), summary_style),
    ]));

    let when = match (ev.start, ev.end) {
        (Some(s), Some(_)) if ev.all_day => {
            format!("{} (All day)", s.format("%a, %b %e %Y"))
        }
        (Some(s), Some(e)) => {
            format!(
                "{} – {}",
                s.format("%a, %b %e %Y %H:%M"),
                e.format("%H:%M %Z")
            )
        }
        (Some(s), None) => s.format("%a, %b %e %Y %H:%M %Z").to_string(),
        _ => ev.start_raw.clone().unwrap_or_default(),
    };
    if !when.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled("When: ", theme::muted_style()),
            Span::styled(when, text_style),
        ]));
    }
    for change in &ev.changes {
        let mut spans = vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled(format!("{}: ", change.field), theme::muted_style()),
        ];
        if let Some(ref prev) = change.previous {
            spans.push(Span::styled(
                truncate_width(prev, inner_w / 3),
                theme::muted_style().add_modifier(Modifier::CROSSED_OUT),
            ));
            spans.push(Span::styled(" → ", theme::muted_style()));
        }
        spans.push(Span::styled(
            truncate_width(&change.current, inner_w.saturating_sub(14)),
            Style::default()
                .fg(if ended {
                    theme::MOCHA_OVERLAY1
                } else {
                    theme::MOCHA_YELLOW
                })
                .add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::from(spans));
    }
    if let Some(ref rrule) = ev.rrule {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled("Repeats: ", theme::muted_style()),
            Span::styled(truncate_width(rrule, inner_w.saturating_sub(10)), sub_style),
        ]));
    }
    if let Some(ref loc) = ev.location {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled("Where: ", theme::muted_style()),
            Span::styled(truncate_width(loc, inner_w.saturating_sub(8)), text_style),
        ]));
    }
    if let Some(ref conf) = ev.conference_url {
        let tag = hyperlinks.register(conf.clone());
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled("Meet: ", theme::muted_style()),
            Span::styled(
                truncate_width(conf, inner_w.saturating_sub(8)),
                theme::link_style().underline_color(tag),
            ),
        ]));
    }
    if let Some(ref org) = ev.organizer {
        let org_str = org
            .name
            .as_deref()
            .map(|n| format!("{n} <{}>", org.email))
            .unwrap_or_else(|| org.email.clone());
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled("Organizer: ", theme::muted_style()),
            Span::styled(
                truncate_width(&org_str, inner_w.saturating_sub(12)),
                sub_style,
            ),
        ]));
    }
    if !ev.attendees.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled(
                format!("Attendees ({}):", ev.attendees.len()),
                theme::muted_style(),
            ),
        ]));
        for att in ev.attendees.iter().take(12) {
            let (icon, icon_color) = match att.partstat {
                PartStat::Accepted => ("✔", theme::MOCHA_GREEN),
                PartStat::Declined => ("✖", theme::MOCHA_RED),
                PartStat::Tentative => ("?", theme::MOCHA_YELLOW),
                PartStat::NeedsAction => ("·", theme::MOCHA_OVERLAY1),
                PartStat::Delegated => ("↪", theme::MOCHA_SKY),
                PartStat::Unknown(_) => ("·", theme::MOCHA_OVERLAY1),
            };
            let who = att
                .name
                .as_deref()
                .map(|n| format!("{n} <{}>", att.email))
                .unwrap_or_else(|| att.email.clone());
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled("│   ", border_style),
                Span::styled(
                    format!("{icon} "),
                    Style::default().fg(if ended {
                        theme::MOCHA_OVERLAY0
                    } else {
                        icon_color
                    }),
                ),
                Span::styled(truncate_width(&who, inner_w.saturating_sub(6)), sub_style),
            ]));
        }
    }

    if ev.kind != CalendarEventKind::Canceled {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", border_style),
            Span::styled(
                "RSVP: [Y] Yes  [M] Maybe  [N] No  ·  [K] Open in cal-dash",
                if ended {
                    theme::muted_style()
                } else {
                    theme::key_hint_style()
                },
            ),
        ]));
    }

    let border_bot = format!("╰{}╯", "─".repeat(inner_w));
    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled(border_bot, border_style),
    ]));
    lines.push(Line::from(Span::styled(rail, rail_style)));
}

fn render_docs_card(
    lines: &mut Vec<Line<'static>>,
    doc: &DocsCommentCard,
    rail: &'static str,
    rail_style: Style,
    width: usize,
    hyperlinks: &mut HyperlinkRegistry,
) {
    let inner_w = width.saturating_sub(6);
    let hdr = format!(" {} ", doc.doc_type.label());
    let border_top = format!(
        "╭─{}{}╮",
        hdr,
        "─".repeat(inner_w.saturating_sub(hdr.len() + 1))
    );
    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled(border_top, Style::default().fg(theme::MOCHA_TEAL)),
    ]));

    let tag = hyperlinks.register(doc.doc_url.clone());
    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled("│ ", Style::default().fg(theme::MOCHA_TEAL)),
        Span::styled(
            truncate_width(&doc.doc_title, inner_w),
            theme::link_style()
                .add_modifier(Modifier::BOLD)
                .underline_color(tag),
        ),
    ]));

    if let Some(ref quote) = doc.quoted_passage {
        for qline in wrap_plain(quote, inner_w.saturating_sub(4)) {
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled("│ ", Style::default().fg(theme::MOCHA_TEAL)),
                Span::styled(
                    format!("▎ {qline}"),
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT1)
                        .bg(theme::TINT_QUOTE_BG)
                        .add_modifier(Modifier::ITALIC),
                ),
            ]));
        }
    }

    for entry in &doc.comments {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", Style::default().fg(theme::MOCHA_TEAL)),
            Span::styled(
                format!("{}: ", entry.author),
                Style::default()
                    .fg(theme::MOCHA_LAVENDER)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate_width(&entry.body, inner_w.saturating_sub(entry.author.len() + 4)),
                theme::text_style(),
            ),
        ]));
    }

    if !doc.is_share_notification && doc.comment_id.is_some() {
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled("│ ", Style::default().fg(theme::MOCHA_TEAL)),
            Span::styled(
                "[r] Reply comment  [D] Resolve  [O] Open doc",
                theme::key_hint_style(),
            ),
        ]));
    }

    let border_bot = format!("╰{}╯", "─".repeat(inner_w));
    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled(border_bot, Style::default().fg(theme::MOCHA_TEAL)),
    ]));
    lines.push(Line::from(Span::styled(rail, rail_style)));
}

fn render_attachments_card(
    lines: &mut Vec<Line<'static>>,
    attachments: &[AttachmentMeta],
    rail: &'static str,
    rail_style: Style,
    width: usize,
) {
    lines.push(Line::from(vec![
        Span::styled(rail, rail_style),
        Span::styled(
            format!(
                "📎 Attachments ({}) — press [i] to download & preview:",
                attachments.len()
            ),
            theme::info_style().add_modifier(Modifier::BOLD),
        ),
    ]));
    for att in attachments {
        let info = format!(
            "  • {} ({}, {})",
            truncate_width(&att.filename, width.saturating_sub(28)),
            att.mime_type,
            format_bytes(att.size)
        );
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled(info, theme::subtext_style()),
        ]));
    }
}

#[allow(clippy::too_many_arguments)]
fn render_content_block(
    lines: &mut Vec<Line<'static>>,
    pending_images: &mut Vec<PendingImageSlot>,
    block: &ContentBlock,
    rail: &'static str,
    rail_style: Style,
    width: usize,
    left_pad: usize,
    show_quotes: bool,
    table_pan: usize,
    inline_images: &HashMap<String, InlineImageMeta>,
    cell_px: (u16, u16),
    hyperlinks: &mut HyperlinkRegistry,
    quote_depth: usize,
) -> bool {
    let mut has_wide_table = false;
    let q_prefix = "▎ ".repeat(quote_depth);
    let eff_w = width.saturating_sub(2 + quote_depth * 2).max(16);

    match block {
        ContentBlock::Heading {
            level,
            spans,
            centered,
        } => {
            let h_style = match *level {
                1 => Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
                2 => Style::default()
                    .fg(theme::MOCHA_SAPPHIRE)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
                _ => Style::default()
                    .fg(theme::MOCHA_TEXT)
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD),
            };
            let wrapped = wrap_styled_spans(spans, eff_w, h_style, hyperlinks);
            let mut max_line_w = 0usize;
            for wline in wrapped {
                let lw: usize = wline.iter().map(|s| s.content.width()).sum();
                max_line_w = max_line_w.max(lw);
                let mut row_spans = vec![Span::styled(rail, rail_style)];
                if !q_prefix.is_empty() {
                    row_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                }
                if *centered && eff_w > lw {
                    row_spans.push(Span::raw(" ".repeat((eff_w - lw) / 2)));
                }
                row_spans.extend(wline);
                lines.push(Line::from(row_spans));
            }
            if *level == 1 && max_line_w > 0 {
                let rule_w = max_line_w.min(eff_w);
                let mut rule_spans = vec![Span::styled(rail, rail_style)];
                if !q_prefix.is_empty() {
                    rule_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                }
                if *centered && eff_w > rule_w {
                    rule_spans.push(Span::raw(" ".repeat((eff_w - rule_w) / 2)));
                }
                rule_spans.push(Span::styled(
                    "─".repeat(rule_w),
                    Style::default().fg(theme::MOCHA_SURFACE2).bg(Color::Reset),
                ));
                lines.push(Line::from(rule_spans));
            }
            lines.push(Line::from(Span::styled(rail, rail_style)));
        }
        ContentBlock::Paragraph { spans, centered } => {
            let wrapped = wrap_styled_spans(spans, eff_w, theme::text_style(), hyperlinks);
            for wline in wrapped {
                let lw: usize = wline.iter().map(|s| s.content.width()).sum();
                let mut row_spans = vec![Span::styled(rail, rail_style)];
                if !q_prefix.is_empty() {
                    row_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                }
                if *centered && eff_w > lw {
                    row_spans.push(Span::raw(" ".repeat((eff_w - lw) / 2)));
                }
                row_spans.extend(wline);
                lines.push(Line::from(row_spans));
            }
            lines.push(Line::from(Span::styled(rail, rail_style)));
        }
        ContentBlock::CodeBlock { language, content } => {
            if let Some(lang) = language {
                lines.push(Line::from(vec![
                    Span::styled(rail, rail_style),
                    Span::styled(format!("```{lang}"), theme::muted_style()),
                ]));
            }
            for cl in content.lines() {
                let truncated = truncate_width(cl, eff_w.saturating_sub(2));
                let tokens = highlight_code_line(&truncated, language.as_deref());
                let mut row_spans = vec![
                    Span::styled(rail, rail_style),
                    Span::styled("  ", Style::default().bg(theme::MOCHA_SURFACE0)),
                ];
                for (tok, kind) in tokens {
                    let style = match kind {
                        CodeTokenKind::Keyword => Style::default()
                            .fg(theme::MOCHA_MAUVE)
                            .bg(theme::MOCHA_SURFACE0),
                        CodeTokenKind::String => Style::default()
                            .fg(theme::MOCHA_GREEN)
                            .bg(theme::MOCHA_SURFACE0),
                        CodeTokenKind::Comment => Style::default()
                            .fg(theme::MOCHA_OVERLAY1)
                            .bg(theme::MOCHA_SURFACE0)
                            .add_modifier(Modifier::ITALIC),
                        CodeTokenKind::Number => Style::default()
                            .fg(theme::MOCHA_PEACH)
                            .bg(theme::MOCHA_SURFACE0),
                        CodeTokenKind::Type => Style::default()
                            .fg(theme::MOCHA_YELLOW)
                            .bg(theme::MOCHA_SURFACE0),
                        CodeTokenKind::Macro => Style::default()
                            .fg(theme::MOCHA_SKY)
                            .bg(theme::MOCHA_SURFACE0),
                        CodeTokenKind::Punctuation => Style::default()
                            .fg(theme::MOCHA_SUBTEXT0)
                            .bg(theme::MOCHA_SURFACE0),
                        CodeTokenKind::Plain => Style::default()
                            .fg(theme::MOCHA_TEXT)
                            .bg(theme::MOCHA_SURFACE0),
                    };
                    row_spans.push(Span::styled(tok, style));
                }
                lines.push(Line::from(row_spans));
            }
            lines.push(Line::from(Span::styled(rail, rail_style)));
        }
        ContentBlock::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => {
            let indent = "  ".repeat(*depth);
            let bullet = if *ordered {
                format!("{}. ", index.unwrap_or(1))
            } else {
                "• ".to_string()
            };
            let wrapped = wrap_styled_spans(
                spans,
                eff_w.saturating_sub(indent.len() + bullet.len()),
                theme::text_style(),
                hyperlinks,
            );
            for (i, wline) in wrapped.into_iter().enumerate() {
                let mut row_spans = vec![Span::styled(rail, rail_style)];
                if i == 0 {
                    row_spans.push(Span::styled(
                        format!("{indent}{bullet}"),
                        theme::accent_style(),
                    ));
                } else {
                    row_spans.push(Span::raw(" ".repeat(indent.len() + bullet.len())));
                }
                row_spans.extend(wline);
                lines.push(Line::from(row_spans));
            }
        }
        ContentBlock::Table(table) => {
            has_wide_table |= render_data_table(lines, table, rail, rail_style, eff_w, table_pan);
        }
        ContentBlock::BlockQuote(inner) => {
            for child in inner {
                has_wide_table |= render_content_block(
                    lines,
                    pending_images,
                    child,
                    rail,
                    rail_style,
                    width,
                    left_pad,
                    show_quotes,
                    table_pan,
                    inline_images,
                    cell_px,
                    hyperlinks,
                    quote_depth + 1,
                );
            }
        }
        ContentBlock::FoldableQuote {
            header,
            preview,
            lines: qlines,
        } => {
            if show_quotes {
                if let Some(h) = header {
                    lines.push(Line::from(vec![
                        Span::styled(rail, rail_style),
                        Span::styled(
                            format!("▾ {h} (Z to fold)"),
                            theme::muted_style().add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                }
                for ql in qlines {
                    for wl in wrap_plain(ql, eff_w.saturating_sub(2)) {
                        lines.push(Line::from(vec![
                            Span::styled(rail, rail_style),
                            Span::styled(
                                format!("▎ {wl}"),
                                Style::default()
                                    .fg(theme::MOCHA_OVERLAY1)
                                    .bg(theme::TINT_QUOTE_BG),
                            ),
                        ]));
                    }
                }
            } else {
                let summary = header
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(preview.as_str());
                lines.push(Line::from(vec![
                    Span::styled(rail, rail_style),
                    Span::styled(
                        format!(
                            "⋯ {} [{} quoted lines — Z to expand]",
                            truncate_width(summary, eff_w.saturating_sub(36)),
                            qlines.len()
                        ),
                        Style::default()
                            .fg(theme::MOCHA_OVERLAY1)
                            .bg(theme::TINT_QUOTE_BG)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
            lines.push(Line::from(Span::styled(rail, rail_style)));
        }
        ContentBlock::HorizontalRule => {
            lines.push(Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled("─".repeat(eff_w), theme::border_style()),
            ]));
        }
        ContentBlock::Image {
            alt,
            src,
            link_url,
            centered,
            ..
        } => {
            if let Some(meta) = inline_images.get(src) {
                if let Some(kitty_id) = meta
                    .kitty_id
                    .filter(|_| meta.width_px > 0 && meta.height_px > 0)
                {
                    let max_cols = eff_w.min(64) as u16;
                    let max_rows = if meta.width_px > meta.height_px.saturating_mul(3) {
                        4
                    } else {
                        14
                    };
                    let (cols, rows) = compute_image_cell_size(
                        meta.width_px,
                        meta.height_px,
                        max_cols,
                        max_rows,
                        cell_px,
                    );
                    let start_line = lines.len();
                    for _ in 0..rows {
                        let mut row_spans = vec![Span::styled(rail, rail_style)];
                        if !q_prefix.is_empty() {
                            row_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                        }
                        lines.push(Line::from(row_spans));
                    }
                    let center_off = if *centered {
                        eff_w.saturating_sub(usize::from(cols)) / 2
                    } else {
                        0
                    };
                    let x_offset = (left_pad + rail.width() + q_prefix.width() + center_off) as u16;
                    pending_images.push(PendingImageSlot {
                        kitty_id,
                        start_line,
                        rows,
                        cols,
                        x_offset,
                        height_px: meta.height_px,
                    });
                    lines.push(Line::from(Span::styled(rail, rail_style)));
                } else if meta.is_loading {
                    let msg = "󰋩 Loading image...";
                    let mut row_spans = vec![Span::styled(rail, rail_style)];
                    if !q_prefix.is_empty() {
                        row_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                    }
                    if *centered && eff_w > msg.width() {
                        row_spans.push(Span::raw(" ".repeat((eff_w - msg.width()) / 2)));
                    } else {
                        row_spans.push(Span::raw("  "));
                    }
                    row_spans.push(Span::styled(
                        msg,
                        theme::muted_style().add_modifier(Modifier::ITALIC),
                    ));
                    lines.push(Line::from(row_spans));
                } else if !alt.trim().is_empty() {
                    let label = format!(
                        "[󰋩 {}]",
                        truncate_width(alt.trim(), eff_w.saturating_sub(6))
                    );
                    let click_url = link_url.as_deref().or_else(|| {
                        (src.starts_with("http://") || src.starts_with("https://"))
                            .then_some(src.as_str())
                    });
                    let style = match click_url {
                        Some(u) => {
                            theme::link_style().underline_color(hyperlinks.register(u.to_string()))
                        }
                        None => theme::info_style(),
                    };
                    let mut row_spans = vec![Span::styled(rail, rail_style)];
                    if !q_prefix.is_empty() {
                        row_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                    }
                    if *centered && eff_w > label.width() {
                        row_spans.push(Span::raw(" ".repeat((eff_w - label.width()) / 2)));
                    }
                    row_spans.push(Span::styled(label, style));
                    lines.push(Line::from(row_spans));
                }
            } else if !alt.trim().is_empty() {
                let label = format!(
                    "[󰋩 {}]",
                    truncate_width(alt.trim(), eff_w.saturating_sub(6))
                );
                let click_url = link_url.as_deref().or_else(|| {
                    (src.starts_with("http://") || src.starts_with("https://"))
                        .then_some(src.as_str())
                });
                let style = match click_url {
                    Some(u) => {
                        theme::link_style().underline_color(hyperlinks.register(u.to_string()))
                    }
                    None => theme::info_style(),
                };
                let mut row_spans = vec![Span::styled(rail, rail_style)];
                if !q_prefix.is_empty() {
                    row_spans.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                }
                if *centered && eff_w > label.width() {
                    row_spans.push(Span::raw(" ".repeat((eff_w - label.width()) / 2)));
                }
                row_spans.push(Span::styled(label, style));
                lines.push(Line::from(row_spans));
            }
        }
        ContentBlock::Button(btn) => {
            let (bg, fg) = match btn.bg {
                Some((r, g, b)) => {
                    let luma =
                        (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
                    let fg = if luma >= 130 {
                        theme::MOCHA_CRUST
                    } else {
                        theme::MOCHA_TEXT
                    };
                    (Color::Rgb(r, g, b), fg)
                }
                None => (theme::MOCHA_BLUE, theme::MOCHA_CRUST),
            };
            let tag = hyperlinks.register(btn.url.clone());
            let label = format!(
                "  {}  ",
                truncate_width(btn.label.trim(), eff_w.saturating_sub(8))
            );
            let pill_w = label.width() + 2; //  + label + 
            let mut row = vec![Span::styled(rail, rail_style)];
            if !q_prefix.is_empty() {
                row.push(Span::styled(q_prefix.clone(), theme::muted_style()));
            }
            if btn.centered && eff_w > pill_w {
                row.push(Span::raw(" ".repeat((eff_w - pill_w) / 2)));
            } else {
                row.push(Span::raw(" "));
            }
            row.push(Span::styled(
                "\u{e0b6}",
                Style::default().fg(bg).bg(Color::Reset),
            ));
            row.push(Span::styled(
                label,
                Style::default()
                    .fg(fg)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
                    .underline_color(tag),
            ));
            row.push(Span::styled(
                "\u{e0b4}",
                Style::default().fg(bg).bg(Color::Reset),
            ));
            lines.push(Line::from(row));
            lines.push(Line::from(Span::styled(rail, rail_style)));
        }
        ContentBlock::NavBar(items) => {
            if !items.is_empty() {
                let mut content_spans: Vec<Span<'static>> = Vec::new();
                let mut content_w = 0usize;
                for (idx, (label, url)) in items.iter().enumerate() {
                    let sep_w = if idx > 0 { 5 } else { 0 };
                    let lw = label.width();
                    if idx > 0 && content_w + sep_w + lw > eff_w {
                        break;
                    }
                    if idx > 0 {
                        content_spans.push(Span::styled(
                            "  ·  ",
                            Style::default().fg(theme::MOCHA_OVERLAY0).bg(Color::Reset),
                        ));
                        content_w += sep_w;
                    }
                    let tag = hyperlinks.register(url.clone());
                    content_spans.push(Span::styled(
                        label.clone(),
                        theme::link_style()
                            .add_modifier(Modifier::BOLD)
                            .underline_color(tag),
                    ));
                    content_w += lw;
                }
                let mut row = vec![Span::styled(rail, rail_style)];
                if !q_prefix.is_empty() {
                    row.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                }
                if eff_w > content_w {
                    row.push(Span::raw(" ".repeat((eff_w - content_w) / 2)));
                }
                row.extend(content_spans);
                lines.push(Line::from(row));

                let mut rule = vec![Span::styled(rail, rail_style)];
                if !q_prefix.is_empty() {
                    rule.push(Span::styled(q_prefix.clone(), theme::muted_style()));
                }
                rule.push(Span::styled("─".repeat(eff_w), theme::border_style()));
                lines.push(Line::from(rule));
                lines.push(Line::from(Span::styled(rail, rail_style)));
            }
        }
    }

    has_wide_table
}

fn render_data_table(
    lines: &mut Vec<Line<'static>>,
    table: &DataTable,
    rail: &'static str,
    rail_style: Style,
    max_width: usize,
    pan: usize,
) -> bool {
    let box_lines = table.render_box_lines();
    if box_lines.is_empty() {
        return false;
    }
    let table_w = box_lines.iter().map(|l| l.width()).max().unwrap_or(0);
    let is_wide = table_w > max_width;

    if is_wide {
        let can_left = pan > 0;
        let can_right = pan + max_width < table_w;
        let left_ind = if can_left { "◂ " } else { "  " };
        let right_ind = if can_right { " ▸" } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled(
                format!("{left_ind}Table (h/l to pan){right_ind}"),
                theme::info_style(),
            ),
        ]));
    }

    for bl in box_lines {
        let visible = slice_columns(&bl, pan, max_width);
        lines.push(Line::from(vec![
            Span::styled(rail, rail_style),
            Span::styled(visible, theme::subtext_style()),
        ]));
    }
    lines.push(Line::from(Span::styled(rail, rail_style)));
    is_wide
}

fn slice_columns(s: &str, start_col: usize, max_cols: usize) -> String {
    let mut col = 0usize;
    let mut out = String::new();
    let mut out_w = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(1);
        if col + cw <= start_col {
            col += cw;
            continue;
        }
        if out_w + cw > max_cols {
            break;
        }
        out.push(ch);
        out_w += cw;
        col += cw;
    }
    out
}

fn styled_span_to_ratatui(
    span: &StyledSpan,
    base: Style,
    hyperlinks: &mut HyperlinkRegistry,
) -> Span<'static> {
    let mut style = base;
    if let Some((r, g, b)) = span.fg {
        style = style.fg(Color::Rgb(r, g, b));
    }
    if span.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if span.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if span.code {
        style = theme::code_style();
    }
    if let Some(ref url) = span.link_url {
        let tag = hyperlinks.register(url.clone());
        style = theme::link_style().underline_color(tag);
        if span.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
    }
    Span::styled(span.text.clone(), style)
}

fn wrap_styled_spans(
    spans: &[StyledSpan],
    max_width: usize,
    base: Style,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<Vec<Span<'static>>> {
    let max_width = max_width.max(8);
    let mut result: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current_line: Vec<Span<'static>> = Vec::new();
    let mut current_w = 0usize;

    for s in spans {
        let rspan = styled_span_to_ratatui(s, base, hyperlinks);
        let style = rspan.style;
        for word in split_preserving_spaces(&s.text) {
            let ww = word.width();
            if current_w > 0 && current_w + ww > max_width {
                result.push(std::mem::take(&mut current_line));
                current_w = 0;
                let trimmed = word.trim_start();
                if trimmed.is_empty() {
                    continue;
                }
                let tw = trimmed.width();
                current_line.push(Span::styled(trimmed.to_string(), style));
                current_w += tw;
            } else {
                current_line.push(Span::styled(word.to_string(), style));
                current_w += ww;
            }
        }
    }

    if !current_line.is_empty() || result.is_empty() {
        result.push(current_line);
    }
    result
}

fn split_preserving_spaces(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_space = false;
    for (idx, ch) in text.char_indices() {
        let sp = ch.is_whitespace();
        if idx > start && sp != in_space {
            out.push(&text[start..idx]);
            start = idx;
        }
        in_space = sp;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn wrap_plain(text: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(8);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for word in split_preserving_spaces(text) {
        let ww = word.width();
        if cur_w > 0 && cur_w + ww > max_width {
            out.push(std::mem::take(&mut cur));
            cur_w = 0;
            let t = word.trim_start();
            cur.push_str(t);
            cur_w += t.width();
        } else {
            cur.push_str(word);
            cur_w += ww;
        }
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gmail::{Header, MessagePart};

    fn make_test_message(id: &str, subject: &str, snippet: &str) -> Message {
        Message {
            id: id.to_string(),
            thread_id: "t1".to_string(),
            label_ids: vec!["INBOX".to_string()],
            snippet: snippet.to_string(),
            history_id: None,
            internal_date: None,
            payload: Some(MessagePart {
                part_id: None,
                mime_type: Some("text/plain".to_string()),
                filename: None,
                headers: vec![
                    Header {
                        name: "From".to_string(),
                        value: "alice@example.com".to_string(),
                    },
                    Header {
                        name: "Subject".to_string(),
                        value: subject.to_string(),
                    },
                ],
                body: None,
                parts: Vec::new(),
            }),
            size_estimate: None,
        }
    }

    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in buf.area.y..buf.area.y + buf.area.height {
            for x in buf.area.x..buf.area.x + buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn thread_renders_left_aligned_without_sidebar_gap() {
        let msg = make_test_message("m1", "Hello Subject", "Fallback snippet text");
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![msg.clone()],
        };
        let mut parsed_cache = HashMap::new();
        parsed_cache.insert(msg.id.clone(), ParsedMsgCache::from_message(&msg));

        let mut state = ThreadViewState::default();
        state.open_thread(&thread);
        let mut hyperlinks = HyperlinkRegistry::new();
        let mut buf = Buffer::empty(Rect::new(0, 0, 170, 16));

        let empty_images = HashMap::new();
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 88,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &empty_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        render_thread(buf.area, &mut buf, &mut ctx);

        // Rail ` ┃ ` starts at x = 1 (so `┃` is at x = 2), NOT centered at x = 40
        assert_eq!(buf[(2, 1)].symbol(), "┃");
        assert_eq!(buf[(2, 1)].fg, theme::MOCHA_BLUE);
        assert!(buffer_text(&buf).contains("Fallback snippet text"));
    }

    #[test]
    fn thread_renders_placeholder_when_completely_empty() {
        let msg = make_test_message("m2", "Image Only", "");
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![msg.clone()],
        };
        let mut parsed_cache = HashMap::new();
        parsed_cache.insert(msg.id.clone(), ParsedMsgCache::from_message(&msg));

        let mut state = ThreadViewState::default();
        state.open_thread(&thread);
        let mut hyperlinks = HyperlinkRegistry::new();
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 12));

        let empty_images = HashMap::new();
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 88,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &empty_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        render_thread(buf.area, &mut buf, &mut ctx);

        assert!(buffer_text(&buf).contains("No text content"));
    }

    #[test]
    fn code_block_renders_syntax_highlighted_tokens() {
        let mut msg = make_test_message("m3", "Code Review", "fn main");
        let code_parsed = ParsedMessage {
            blocks: vec![ContentBlock::CodeBlock {
                language: Some("rust".to_string()),
                content: "fn main() { let x = \"hi\"; // ok\n}".to_string(),
            }],
            links: Vec::new(),
        };
        msg.payload = None;
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![msg.clone()],
        };
        let mut parsed_cache = HashMap::new();
        parsed_cache.insert(
            msg.id.clone(),
            ParsedMsgCache {
                parsed: code_parsed,
                ics: None,
                docs: None,
                attachments: Vec::new(),
                plain_text: String::new(),
            },
        );
        let mut state = ThreadViewState::default();
        state.open_thread(&thread);
        let mut hyperlinks = HyperlinkRegistry::new();
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 14));
        let empty_images = HashMap::new();
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 88,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &empty_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        render_thread(buf.area, &mut buf, &mut ctx);

        // Verify keyword `fn` was colored Mauve and string `"hi"` was colored Green
        let mut saw_mauve_fn = false;
        let mut saw_green_str = false;
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                if c.symbol() == "f" && c.fg == theme::MOCHA_MAUVE {
                    saw_mauve_fn = true;
                }
                if c.symbol() == "\"" && c.fg == theme::MOCHA_GREEN {
                    saw_green_str = true;
                }
            }
        }
        assert!(saw_mauve_fn);
        assert!(saw_green_str);
    }

    #[test]
    fn thread_find_auto_expands_collapsed_matching_message() {
        let m1 = make_test_message("m1", "Thread", "secret_needle_42 inside older msg");
        let m2 = make_test_message("m2", "Thread", "latest message");
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![m1.clone(), m2.clone()],
        };
        let mut parsed_cache = HashMap::new();
        parsed_cache.insert(m1.id.clone(), ParsedMsgCache::from_message(&m1));
        parsed_cache.insert(m2.id.clone(), ParsedMsgCache::from_message(&m2));

        let mut state = ThreadViewState::default();
        state.open_thread(&thread);
        // m1 (index 0) is older & read, so initially collapsed
        assert!(!state.expanded_msgs.contains(&0));

        state.find_query = "secret_needle_42".to_string();
        let mut hyperlinks = HyperlinkRegistry::new();
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 20));
        let empty_images = HashMap::new();
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 88,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &empty_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        render_thread(buf.area, &mut buf, &mut ctx);

        assert!(state.expanded_msgs.contains(&0));
        assert!(!state.find_match_lines.is_empty());
    }

    #[test]
    fn calendar_card_renders_updated_diff_canceled_and_ended_dimming() {
        let mut reg = HyperlinkRegistry::new();
        let past = Local::now() - chrono::Duration::hours(3);

        // 1. Updated + ended event with field diff
        let updated_ev = IcsEvent {
            uid: "u1".to_string(),
            summary: "Architecture Sync".to_string(),
            kind: CalendarEventKind::Updated,
            end: Some(past),
            changes: vec![crate::ics::CalendarFieldChange {
                field: "When".to_string(),
                previous: Some("10:00".to_string()),
                current: "11:00".to_string(),
            }],
            ..Default::default()
        };
        let mut lines = Vec::new();
        render_ics_card(
            &mut lines,
            &updated_ev,
            "┃ ",
            Style::default(),
            80,
            &mut reg,
        );
        let text: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Updated Event (Ended)"));
        assert!(text.contains("10:00"));
        assert!(text.contains("11:00"));

        // 2. Canceled future event has strikethrough summary and no RSVP line
        let canceled_ev = IcsEvent {
            uid: "c1".to_string(),
            summary: "Canceled Standup".to_string(),
            kind: CalendarEventKind::Canceled,
            end: Some(Local::now() + chrono::Duration::hours(2)),
            ..Default::default()
        };
        let mut c_lines = Vec::new();
        render_ics_card(
            &mut c_lines,
            &canceled_ev,
            "┃ ",
            Style::default(),
            80,
            &mut reg,
        );
        let c_text: String = c_lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(c_text.contains("Canceled Event"));
        assert!(!c_text.contains("RSVP:"));
    }

    #[test]
    fn renders_cta_button_and_navbar_with_osc8_links() {
        let mut msg = make_test_message("m_rich", "Newsletter", "snippet");
        msg.payload = None;
        let parsed = ParsedMessage {
            blocks: vec![
                ContentBlock::NavBar(vec![
                    (
                        "KEYBOARD KITS".to_string(),
                        "https://example.com/kits".to_string(),
                    ),
                    (
                        "PARTS & GOODIES".to_string(),
                        "https://example.com/parts".to_string(),
                    ),
                ]),
                ContentBlock::Heading {
                    level: 1,
                    spans: vec![StyledSpan {
                        text: "THANK YOU!".to_string(),
                        bold: true,
                        italic: false,
                        code: false,
                        link_url: None,
                        fg: None,
                    }],
                    centered: true,
                },
                ContentBlock::Button(crate::parse::ButtonBlock {
                    label: "Review now".to_string(),
                    url: "https://example.com/review".to_string(),
                    bg: Some((137, 180, 250)),
                    centered: true,
                }),
            ],
            links: Vec::new(),
        };
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![msg.clone()],
        };
        let mut parsed_cache = HashMap::new();
        parsed_cache.insert(
            msg.id.clone(),
            ParsedMsgCache {
                parsed,
                ics: None,
                docs: None,
                attachments: Vec::new(),
                plain_text: String::new(),
            },
        );
        let mut state = ThreadViewState::default();
        state.open_thread(&thread);
        let mut hyperlinks = HyperlinkRegistry::new();
        let empty_images = HashMap::new();
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 20));
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 80,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &empty_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        let (_, placements) = render_thread(buf.area, &mut buf, &mut ctx);
        assert!(placements.is_empty());

        let text = buffer_text(&buf);
        assert!(text.contains("KEYBOARD KITS  ·  PARTS & GOODIES"));
        assert!(text.contains("THANK YOU!"));
        assert!(!text.contains("# THANK YOU!"));
        assert!(text.contains("\u{e0b6}  Review now  \u{e0b4}"));
        assert!(hyperlinks.len() >= 3);
    }

    #[test]
    fn inline_image_reserves_rows_and_crops_top_and_bottom_in_viewport() {
        let mut msg = make_test_message("m_img", "Photo Mail", "snippet");
        msg.payload = None;
        let parsed = ParsedMessage {
            blocks: vec![
                ContentBlock::Image {
                    alt: "Hero Product".to_string(),
                    src: "https://example.com/hero.png".to_string(),
                    width_px: Some(400),
                    height_px: Some(200),
                    link_url: None,
                    centered: true,
                },
                ContentBlock::Paragraph {
                    spans: vec![StyledSpan {
                        text: "Caption below image".to_string(),
                        bold: false,
                        italic: false,
                        code: false,
                        link_url: None,
                        fg: None,
                    }],
                    centered: false,
                },
            ],
            links: Vec::new(),
        };
        let thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![msg.clone()],
        };
        let mut parsed_cache = HashMap::new();
        parsed_cache.insert(
            msg.id.clone(),
            ParsedMsgCache {
                parsed,
                ics: None,
                docs: None,
                attachments: Vec::new(),
                plain_text: String::new(),
            },
        );
        let mut inline_images = HashMap::new();
        inline_images.insert(
            "https://example.com/hero.png".to_string(),
            InlineImageMeta {
                kitty_id: Some(7),
                width_px: 320,
                height_px: 160,
                is_loading: false,
            },
        );

        // 320x160 at cell_px=(8,16) => 40 cols x 10 rows (fits within max_cols=64, max_rows=14).
        let mut state = ThreadViewState::default();
        state.open_thread(&thread);
        let mut hyperlinks = HyperlinkRegistry::new();

        // 1. Tall viewport: full uncropped image (10 rows, src_y=0, src_h=0)
        let mut buf_full = Buffer::empty(Rect::new(0, 0, 100, 24));
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 80,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &inline_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        let (_, full_placements) = render_thread(buf_full.area, &mut buf_full, &mut ctx);
        assert_eq!(full_placements.len(), 1);
        let p_full = full_placements[0];
        assert_eq!(p_full.image_id, 7);
        assert_eq!(p_full.cols, 40);
        assert_eq!(p_full.rows, 10);
        assert_eq!(p_full.src_y, 0);
        assert_eq!(p_full.src_h, 0);
        // Header is 1 row (y=0), body starts at y=1; msg header + divider = 2 lines => image starts at y=3
        let img_start_line = usize::from(p_full.row - 1);

        // 2. Short viewport (height=8 => body_area height=7): bottom-cropped
        let mut buf_bot = Buffer::empty(Rect::new(0, 0, 100, 8));
        state.scroll = 0;
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 80,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &inline_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        let (_, bot_placements) = render_thread(buf_bot.area, &mut buf_bot, &mut ctx);
        assert_eq!(bot_placements.len(), 1);
        let p_bot = bot_placements[0];
        assert_eq!(p_bot.src_y, 0);
        assert!(p_bot.rows < 10);
        assert!(p_bot.src_h > 0 && p_bot.src_h < 160);

        // 3. Scrolled halfway past image top in a 10-row terminal (body_area.height=9, scroll_max >= 6):
        // top-cropped (src_y > 0, row == body_area.y == 1)
        state.scroll = img_start_line + 4;
        let mut buf_top = Buffer::empty(Rect::new(0, 0, 100, 10));
        let mut ctx = ThreadRenderContext {
            thread: &thread,
            labels: &[],
            reading_width: 80,
            syncing: false,
            spinner_tick: 0,
            parsed_cache: &parsed_cache,
            inline_images: &inline_images,
            cell_px: (8, 16),
            hyperlinks: &mut hyperlinks,
            state: &mut state,
        };
        let (_, top_placements) = render_thread(buf_top.area, &mut buf_top, &mut ctx);
        assert_eq!(top_placements.len(), 1);
        let p_top = top_placements[0];
        assert_eq!(p_top.row, 1);
        assert_eq!(p_top.rows, 6);
        assert_eq!(p_top.src_y, 64); // 4/10 * 160
        assert_eq!(p_top.src_h, 96); // 6/10 * 160
    }
}
