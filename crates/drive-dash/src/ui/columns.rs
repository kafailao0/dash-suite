//! Adaptive 1:3:4 Yazi Miller columns (`Parent | Current | Preview`) and rich preview renderer.

use std::collections::HashSet;

use chrono::Utc;
use dash_ui::footer::SPINNER_FRAMES;
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::IconStyle;
use crate::model::{format_compact_time, format_size, DriveItem};
use crate::ui::{truncate_to_width, ClipboardMode, LayoutMetrics};

/// Loaded content displayed in the right-hand preview pane below the compact metadata header.
#[derive(Debug, Clone)]
pub enum PreviewContent {
    None,
    Loading,
    Folder {
        items: Vec<DriveItem>,
        loading: bool,
    },
    Text {
        lines: Vec<String>,
        truncated: bool,
        kind_hint: String,
    },
    Image {
        image_id: u32,
        width: u32,
        height: u32,
        caption: String,
    },
    Info(String),
    Error(String),
}

/// Inputs for rendering the adaptive Miller columns.
pub struct ColumnsView<'a> {
    pub parent_items: Option<&'a [DriveItem]>,
    pub parent_active_id: Option<&'a str>,
    pub current_items: &'a [DriveItem],
    pub current_loading: bool,
    pub current_error: Option<&'a str>,
    pub cursor: usize,
    pub scroll: usize,
    pub selected_ids: &'a HashSet<String>,
    pub visual_range: Option<(usize, usize)>,
    pub clipboard_ids: &'a HashSet<String>,
    pub clipboard_mode: Option<ClipboardMode>,
    pub preview_item: Option<&'a DriveItem>,
    pub preview_content: &'a PreviewContent,
    pub preview_scroll: usize,
    pub show_parent: bool,
    pub icon_style: IconStyle,
    pub inline_images_enabled: bool,
    pub spinner_tick: usize,
}

/// Compute adaptive column rectangles based on terminal width and `show_parent`:
/// - `show_parent && width >= 100`: 3 columns (`Parent | Current | Preview` in 1:3:4 ratio)
/// - `width >= 65`: 2 columns (`Current | Preview` in 4:5 ratio, default)
/// - `width < 65`: 1 column (`Current`)
pub fn compute_miller_layout(area: Rect, show_parent: bool) -> (Option<Rect>, Rect, Option<Rect>) {
    if show_parent && area.width >= 100 {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Ratio(1, 8),
                Constraint::Length(1),
                Constraint::Ratio(3, 8),
                Constraint::Length(1),
                Constraint::Ratio(4, 8),
            ])
            .split(area);
        (Some(chunks[0]), chunks[2], Some(chunks[4]))
    } else if area.width >= 65 {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Ratio(4, 9),
                Constraint::Length(1),
                Constraint::Ratio(5, 9),
            ])
            .split(area);
        (None, chunks[0], Some(chunks[2]))
    } else {
        (None, area, None)
    }
}

/// Render the adaptive Miller columns and populate hit-test & Kitty image rects in `metrics`.
pub fn render_columns(
    area: Rect,
    buf: &mut Buffer,
    view: &ColumnsView<'_>,
    hyperlinks: &mut HyperlinkRegistry,
    metrics: &mut LayoutMetrics,
) {
    if area.width < 10 || area.height < 2 {
        return;
    }

    // Clear with transparent base
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    let (parent_rect, current_rect, preview_rect) = compute_miller_layout(area, view.show_parent);
    metrics.parent_col = parent_rect;
    metrics.current_col = current_rect;
    metrics.preview_col = preview_rect;
    metrics.current_list_top_y = current_rect.y;
    metrics.current_list_rows = usize::from(current_rect.height);
    metrics.preview_image_rect = None;

    let divider_style = Style::default().fg(theme::MOCHA_SURFACE1).bg(Color::Reset);

    if let Some(pr) = parent_rect {
        render_parent_column(pr, buf, view);
        draw_vertical_divider(pr.x + pr.width, area.y, area.height, divider_style, buf);
    }

    render_current_column(current_rect, buf, view, hyperlinks);

    if let Some(pvr) = preview_rect {
        draw_vertical_divider(
            current_rect.x + current_rect.width,
            area.y,
            area.height,
            divider_style,
            buf,
        );
        metrics.preview_image_rect = render_preview_column(pvr, buf, view, hyperlinks);
    }
}

fn draw_vertical_divider(x: u16, y: u16, height: u16, style: Style, buf: &mut Buffer) {
    if x >= buf.area.x + buf.area.width {
        return;
    }
    for row in y..y + height {
        if row < buf.area.y + buf.area.height {
            buf[(x, row)].set_symbol("│").set_style(style);
        }
    }
}

fn render_parent_column(area: Rect, buf: &mut Buffer, view: &ColumnsView<'_>) {
    let Some(items) = view.parent_items else {
        return;
    };
    if items.is_empty() || area.width < 4 {
        return;
    }

    let visible = usize::from(area.height);
    let active_idx = view
        .parent_active_id
        .and_then(|aid| items.iter().position(|i| i.id == aid))
        .unwrap_or(0);
    let scroll = if active_idx >= visible {
        active_idx + 1 - visible
    } else {
        0
    };

    let max_w = usize::from(area.width);
    for (row_offset, item) in items.iter().skip(scroll).take(visible).enumerate() {
        let y = area.y + row_offset as u16;
        let is_active = view.parent_active_id == Some(item.id.as_str());
        let (icon, icon_color) = item.icon_and_color(view.icon_style);

        let bg = if is_active {
            theme::MOCHA_SURFACE0
        } else {
            Color::Reset
        };
        let fg = if is_active {
            theme::MOCHA_LAVENDER
        } else if item.is_folder() {
            theme::MOCHA_SUBTEXT1
        } else {
            theme::MOCHA_OVERLAY1
        };

        // Paint full row background when active
        if is_active {
            let fill_style = Style::default().fg(fg).bg(bg);
            for x in area.x..area.x + area.width {
                buf[(x, y)].set_symbol(" ").set_style(fill_style);
            }
        }

        let icon_str = format!(" {icon} ");
        let name_budget = max_w.saturating_sub(icon_str.width() + 1);
        let name = truncate_to_width(&item.name, name_budget);
        let mut name_style = Style::default().fg(fg).bg(bg);
        if is_active {
            name_style = name_style.add_modifier(Modifier::BOLD);
        }
        let line = Line::from(vec![
            Span::styled(icon_str, Style::default().fg(icon_color).bg(bg)),
            Span::styled(name, name_style),
        ]);
        buf.set_line(area.x, y, &line, area.width);
    }
}

fn render_current_column(
    area: Rect,
    buf: &mut Buffer,
    view: &ColumnsView<'_>,
    hyperlinks: &mut HyperlinkRegistry,
) {
    if area.width < 6 || area.height == 0 {
        return;
    }

    if view.current_items.is_empty() {
        let pad_x = area.x + 2;
        let text_w = area.width.saturating_sub(3);
        let y0 = area.y + 1.min(area.height.saturating_sub(1));
        if view.current_loading {
            let frame = SPINNER_FRAMES[view.spinner_tick % SPINNER_FRAMES.len()];
            buf.set_line(
                pad_x,
                y0,
                &Line::from(Span::styled(
                    format!("{frame} Loading folder…"),
                    theme::info_style(),
                )),
                text_w,
            );
        } else if let Some(err) = view.current_error {
            let mut y = y0;
            buf.set_line(
                pad_x,
                y,
                &Line::from(Span::styled(
                    "Unable to load folder",
                    theme::error_style().add_modifier(Modifier::BOLD),
                )),
                text_w,
            );
            y += 2;
            // Word-wrap error message cleanly inside the center column
            let max_w = usize::from(text_w).max(10);
            let mut cur = String::new();
            let mut activation_url: Option<String> = None;
            for word in err.split_whitespace() {
                if word.starts_with("https://") && activation_url.is_none() {
                    activation_url = Some(word.trim_end_matches(['.', ',', ')', ']']).to_string());
                }
                if cur.is_empty() {
                    cur.push_str(word);
                } else if cur.width() + 1 + word.width() <= max_w {
                    cur.push(' ');
                    cur.push_str(word);
                } else {
                    if y < area.y + area.height {
                        buf.set_line(
                            pad_x,
                            y,
                            &Line::from(Span::styled(cur.clone(), theme::subtext_style())),
                            text_w,
                        );
                        y += 1;
                    }
                    cur = word.to_string();
                }
            }
            if !cur.is_empty() && y < area.y + area.height {
                buf.set_line(
                    pad_x,
                    y,
                    &Line::from(Span::styled(cur, theme::subtext_style())),
                    text_w,
                );
                y += 2;
            }
            if let Some(url) = activation_url {
                if y < area.y + area.height {
                    let tag = hyperlinks.register(url);
                    buf.set_line(
                        pad_x,
                        y,
                        &Line::from(Span::styled(
                            "Open activation link in browser ↗",
                            theme::link_style().underline_color(tag),
                        )),
                        text_w,
                    );
                    y += 2;
                }
            }
            if y < area.y + area.height {
                buf.set_line(
                    pad_x,
                    y,
                    &Line::from(Span::styled(
                        "Press R to retry once enabled.",
                        theme::info_style(),
                    )),
                    text_w,
                );
            }
        } else {
            buf.set_line(
                pad_x,
                y0,
                &Line::from(Span::styled("(empty folder)", theme::muted_style())),
                text_w,
            );
        }
        return;
    }

    let now = Utc::now();
    let visible = usize::from(area.height);
    let max_w = usize::from(area.width);
    let show_meta = max_w >= 34;

    for (row_offset, item) in view
        .current_items
        .iter()
        .enumerate()
        .skip(view.scroll)
        .take(visible)
    {
        let idx = row_offset;
        let y = area.y + (idx - view.scroll) as u16;
        let is_cursor = idx == view.cursor;
        let is_selected = view.selected_ids.contains(&item.id);
        let is_visual = view
            .visual_range
            .is_some_and(|(lo, hi)| idx >= lo && idx <= hi);
        let is_clipped = view.clipboard_ids.contains(&item.id);

        let bg = if is_cursor {
            theme::MOCHA_SURFACE0
        } else if is_selected || is_visual {
            theme::TINT_SELECTION_BG
        } else {
            Color::Reset
        };

        // Fill row background cleanly
        let row_fill = Style::default().bg(bg);
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(row_fill);
        }

        // Left 2-char status gutter (selection / visual / clipboard)
        let (gutter, gutter_color) = if is_clipped {
            match view.clipboard_mode {
                Some(ClipboardMode::Cut) => ("✂ ", theme::MOCHA_PEACH),
                Some(ClipboardMode::Yank) => ("▌ ", theme::MOCHA_GREEN),
                None => ("  ", theme::MOCHA_OVERLAY0),
            }
        } else if is_selected || is_visual {
            ("▌ ", theme::MOCHA_GREEN)
        } else if is_cursor {
            ("▸ ", theme::MOCHA_LAVENDER)
        } else {
            ("  ", theme::MOCHA_OVERLAY0)
        };

        let (icon, icon_color) = item.icon_and_color(view.icon_style);
        let icon_seg = format!("{icon} ");

        // Build right-aligned metadata (star + shared + size/type + modified)
        let mut right_str = String::new();
        if show_meta {
            let size_or_kind = if item.is_folder() {
                "dir".to_string()
            } else if let Some(sz) = item.size {
                format_size(sz)
            } else if item.is_google_doc() {
                "doc".to_string()
            } else if item.is_google_sheet() {
                "xls".to_string()
            } else if item.is_google_slide() {
                "ppt".to_string()
            } else {
                "—".to_string()
            };
            let date_str = item
                .modified_time
                .map(|t| format_compact_time(t, now))
                .unwrap_or_default();
            if max_w >= 50 && !date_str.is_empty() {
                right_str = format!(" {size_or_kind:>5}  {date_str:>10} ");
            } else {
                right_str = format!(" {size_or_kind:>5} ");
            }
        }

        let mut badges = String::new();
        if item.starred {
            badges.push_str(" ★");
        }
        if item.shared && !item.is_shared_drive {
            badges.push_str(" ⇄");
        }
        if item.is_shortcut() {
            badges.push_str(" ↗");
        }

        let prefix_w = gutter.width() + icon_seg.width();
        let right_w = right_str.width();
        let badge_w = badges.width();
        let name_budget = max_w.saturating_sub(prefix_w + right_w + badge_w + 1);
        let name_disp = truncate_to_width(&item.name, name_budget);

        let name_fg = if item.is_folder() {
            theme::MOCHA_BLUE
        } else if is_cursor {
            theme::MOCHA_TEXT
        } else {
            theme::MOCHA_SUBTEXT1
        };
        let mut name_style = Style::default().fg(name_fg).bg(bg);
        if is_cursor || item.is_folder() {
            name_style = name_style.add_modifier(Modifier::BOLD);
        }

        let mut spans = vec![
            Span::styled(gutter, Style::default().fg(gutter_color).bg(bg)),
            Span::styled(icon_seg, Style::default().fg(icon_color).bg(bg)),
            Span::styled(name_disp, name_style),
        ];
        if !badges.is_empty() {
            spans.push(Span::styled(
                badges,
                Style::default().fg(theme::MOCHA_YELLOW).bg(bg),
            ));
        }
        buf.set_line(area.x, y, &Line::from(spans), area.width);

        if right_w > 0 && right_w < max_w {
            let rx = area.x + area.width - right_w as u16;
            let meta_style = Style::default().fg(theme::MOCHA_OVERLAY1).bg(bg);
            buf.set_line(
                rx,
                y,
                &Line::from(Span::styled(right_str, meta_style)),
                right_w as u16,
            );
        }
    }
}

/// Render the right preview column: compact 3-line metadata header + live content/Kitty area.
/// Returns `Some(image_rect)` when a Kitty image placement should be drawn over that area.
fn render_preview_column(
    area: Rect,
    buf: &mut Buffer,
    view: &ColumnsView<'_>,
    hyperlinks: &mut HyperlinkRegistry,
) -> Option<Rect> {
    if area.width < 12 || area.height < 4 {
        return None;
    }

    let Some(item) = view.preview_item else {
        buf.set_line(
            area.x + 1,
            area.y + 1,
            &Line::from(Span::styled("No item selected", theme::muted_style())),
            area.width.saturating_sub(2),
        );
        return None;
    };

    let pad_x = area.x + 1;
    let text_w = area.width.saturating_sub(2);
    let text_w_usize = usize::from(text_w);
    let mut y = area.y;

    // Header Line 1: Icon + Title + Kind pill
    let (icon, icon_color) = item.icon_and_color(view.icon_style);
    let kind_badge = format!(" [{}]", item.kind_label());
    let title_budget = text_w_usize.saturating_sub(icon.width() + 1 + kind_badge.width());
    let title_disp = truncate_to_width(&item.name, title_budget);
    let line1 = Line::from(vec![
        Span::styled(format!("{icon} "), Style::default().fg(icon_color)),
        Span::styled(
            title_disp,
            Style::default()
                .fg(theme::MOCHA_TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(kind_badge, Style::default().fg(theme::MOCHA_MAUVE)),
    ]);
    buf.set_line(pad_x, y, &line1, text_w);
    y += 1;

    // Header Line 2: Size · Modified · Owner
    if y < area.y + area.height {
        let size_s = item.size.map(format_size).unwrap_or_else(|| {
            if item.is_folder() {
                "Folder".into()
            } else {
                "Cloud".into()
            }
        });
        let mod_s = item
            .modified_time
            .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "—".to_string());
        let owner_s = item.owner_display();
        let meta = format!("{size_s} · {mod_s} · {owner_s}");
        buf.set_line(
            pad_x,
            y,
            &Line::from(Span::styled(
                truncate_to_width(&meta, text_w_usize),
                theme::subtext_style(),
            )),
            text_w,
        );
        y += 1;
    }

    // Header Line 3: Status badges + clickable OSC 8 Drive link
    if y < area.y + area.height {
        let mut spans: Vec<Span<'static>> = Vec::new();
        if item.starred {
            spans.push(Span::styled(
                "★ Starred  ",
                Style::default().fg(theme::MOCHA_YELLOW),
            ));
        }
        if item.shared {
            spans.push(Span::styled(
                "⇄ Shared  ",
                Style::default().fg(theme::MOCHA_SAPPHIRE),
            ));
        }
        if item.trashed {
            spans.push(Span::styled(
                "⌫ Trashed  ",
                Style::default().fg(theme::MOCHA_RED),
            ));
        }
        let url = item.browser_url();
        let tag = hyperlinks.register(url);
        spans.push(Span::styled(
            "Open in Drive ↗",
            theme::link_style().underline_color(tag),
        ));
        buf.set_line(pad_x, y, &Line::from(spans), text_w);
        y += 1;
    }

    // Thin divider below compact metadata header
    if y < area.y + area.height {
        let rule_style = Style::default().fg(theme::MOCHA_SURFACE1).bg(Color::Reset);
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol("─").set_style(rule_style);
        }
        y += 1;
    }

    if y >= area.y + area.height {
        return None;
    }

    let body_area = Rect::new(pad_x, y, text_w, (area.y + area.height).saturating_sub(y));
    let body_rows = usize::from(body_area.height);

    match view.preview_content {
        PreviewContent::None => None,
        PreviewContent::Loading => {
            let frame = SPINNER_FRAMES[view.spinner_tick % SPINNER_FRAMES.len()];
            buf.set_line(
                body_area.x,
                body_area.y,
                &Line::from(Span::styled(
                    format!("{frame} Loading preview…"),
                    theme::info_style(),
                )),
                body_area.width,
            );
            None
        }
        PreviewContent::Folder { items, loading } => {
            if items.is_empty() {
                let msg = if *loading {
                    let frame = SPINNER_FRAMES[view.spinner_tick % SPINNER_FRAMES.len()];
                    format!("{frame} Loading folder…")
                } else {
                    "(empty folder)".to_string()
                };
                buf.set_line(
                    body_area.x,
                    body_area.y,
                    &Line::from(Span::styled(msg, theme::muted_style())),
                    body_area.width,
                );
                return None;
            }
            for (row_idx, child) in items
                .iter()
                .skip(view.preview_scroll)
                .take(body_rows)
                .enumerate()
            {
                let cy = body_area.y + row_idx as u16;
                let (c_icon, c_color) = child.icon_and_color(view.icon_style);
                let sz = if child.is_folder() {
                    String::new()
                } else {
                    child.size.map(format_size).unwrap_or_default()
                };
                let sz_pad = if sz.is_empty() { 0 } else { sz.width() + 2 };
                let name_budget =
                    usize::from(body_area.width).saturating_sub(c_icon.width() + 1 + sz_pad);
                let name_disp = truncate_to_width(&child.name, name_budget);
                let fg = if child.is_folder() {
                    theme::MOCHA_BLUE
                } else {
                    theme::MOCHA_TEXT
                };
                let line = Line::from(vec![
                    Span::styled(format!("{c_icon} "), Style::default().fg(c_color)),
                    Span::styled(name_disp, Style::default().fg(fg)),
                ]);
                buf.set_line(body_area.x, cy, &line, body_area.width);
                if !sz.is_empty() && sz.width() < usize::from(body_area.width) {
                    let sx = body_area.x + body_area.width - sz.width() as u16;
                    buf.set_line(
                        sx,
                        cy,
                        &Line::from(Span::styled(sz.as_str(), theme::muted_style())),
                        sz.width() as u16,
                    );
                }
            }
            None
        }
        PreviewContent::Text {
            lines,
            truncated,
            kind_hint,
        } => {
            if lines.is_empty() {
                buf.set_line(
                    body_area.x,
                    body_area.y,
                    &Line::from(Span::styled("(empty file)", theme::muted_style())),
                    body_area.width,
                );
                return None;
            }
            let total_lines = lines.len();
            let reserve_footer = if *truncated || total_lines > body_rows {
                1
            } else {
                0
            };
            let visible_rows = body_rows.saturating_sub(reserve_footer);
            for (idx, raw_line) in lines
                .iter()
                .skip(view.preview_scroll)
                .take(visible_rows)
                .enumerate()
            {
                let ly = body_area.y + idx as u16;
                let line_style = style_preview_line(raw_line, kind_hint);
                let clean = raw_line.replace('\t', "    ");
                let disp = truncate_to_width(&clean, usize::from(body_area.width));
                buf.set_line(
                    body_area.x,
                    ly,
                    &Line::from(Span::styled(disp, line_style)),
                    body_area.width,
                );
            }
            if reserve_footer > 0 {
                let status = format!(
                    "{kind_hint} · lines {}-{}/{}{}",
                    (view.preview_scroll + 1).min(total_lines),
                    (view.preview_scroll + visible_rows).min(total_lines),
                    total_lines,
                    if *truncated { " (truncated)" } else { "" }
                );
                buf.set_line(
                    body_area.x,
                    body_area.y + body_area.height - 1,
                    &Line::from(Span::styled(
                        truncate_to_width(&status, usize::from(body_area.width)),
                        theme::dim_style(),
                    )),
                    body_area.width,
                );
            }
            None
        }
        PreviewContent::Image {
            width,
            height,
            caption,
            ..
        } => {
            if view.inline_images_enabled && body_area.height >= 3 {
                let caption_y = body_area.y + body_area.height - 1;
                let cap = format!("{caption} ({width}×{height} px)");
                buf.set_line(
                    body_area.x,
                    caption_y,
                    &Line::from(Span::styled(
                        truncate_to_width(&cap, usize::from(body_area.width)),
                        theme::dim_style(),
                    )),
                    body_area.width,
                );
                Some(Rect::new(
                    body_area.x,
                    body_area.y,
                    body_area.width,
                    body_area.height.saturating_sub(1),
                ))
            } else {
                let cap = format!("{caption} ({width}×{height} px) — inline preview disabled");
                buf.set_line(
                    body_area.x,
                    body_area.y,
                    &Line::from(Span::styled(
                        truncate_to_width(&cap, usize::from(body_area.width)),
                        theme::muted_style(),
                    )),
                    body_area.width,
                );
                None
            }
        }
        PreviewContent::Info(msg) => {
            for (idx, line) in msg.lines().take(body_rows).enumerate() {
                buf.set_line(
                    body_area.x,
                    body_area.y + idx as u16,
                    &Line::from(Span::styled(
                        truncate_to_width(line, usize::from(body_area.width)),
                        theme::muted_style(),
                    )),
                    body_area.width,
                );
            }
            None
        }
        PreviewContent::Error(err) => {
            buf.set_line(
                body_area.x,
                body_area.y,
                &Line::from(Span::styled(
                    truncate_to_width(err, usize::from(body_area.width)),
                    theme::error_style(),
                )),
                body_area.width,
            );
            None
        }
    }
}

fn style_preview_line(line: &str, kind_hint: &str) -> Style {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') && (kind_hint.contains("Markdown") || kind_hint.contains("Doc")) {
        Style::default()
            .fg(theme::MOCHA_MAUVE)
            .add_modifier(Modifier::BOLD)
    } else if trimmed.starts_with("//") || trimmed.starts_with("# ") || trimmed.starts_with("--") {
        Style::default().fg(theme::MOCHA_OVERLAY1)
    } else if trimmed.starts_with("```") {
        Style::default().fg(theme::MOCHA_TEAL)
    } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        Style::default().fg(theme::MOCHA_TEXT)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT1)
    }
}

/// Format CSV text into a clean aligned table for Google Sheets / `.csv` preview.
pub fn format_csv_preview(raw: &str, max_rows: usize) -> Vec<String> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in raw.lines().take(max_rows) {
        rows.push(parse_csv_row(line));
    }
    if rows.is_empty() {
        return Vec::new();
    }
    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0).min(12);
    let mut widths = vec![0usize; col_count];
    for row in &rows {
        for (c, cell) in row.iter().take(col_count).enumerate() {
            widths[c] = widths[c].max(cell.width().min(22));
        }
    }

    let mut out = Vec::with_capacity(rows.len() + 1);
    for (r_idx, row) in rows.iter().enumerate() {
        let mut line = String::new();
        for (c, &w) in widths.iter().enumerate() {
            if c > 0 {
                line.push_str(" │ ");
            }
            let val = row.get(c).map(String::as_str).unwrap_or("");
            let trunc = truncate_to_width(val, w.max(1));
            let pad = w.saturating_sub(trunc.width());
            line.push_str(&trunc);
            line.push_str(&" ".repeat(pad));
        }
        out.push(line);
        if r_idx == 0 && rows.len() > 1 {
            let sep = widths
                .iter()
                .map(|&w| "─".repeat(w.max(1)))
                .collect::<Vec<_>>()
                .join("─┼─");
            out.push(sep);
        }
    }
    out
}

fn parse_csv_row(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            }
            '"' if !in_quotes => in_quotes = true,
            ',' if !in_quotes => {
                cells.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    cells.push(current.trim().to_string());
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_miller_layout_collapses_at_thresholds() {
        // Default 2-column layout (show_parent = false)
        let (p2_wide, c2_wide, v2_wide) = compute_miller_layout(Rect::new(0, 0, 120, 30), false);
        assert!(p2_wide.is_none());
        assert!(v2_wide.is_some());
        assert!(c2_wide.width > 0);

        // Optional 3-column layout (show_parent = true)
        let (p3, c3, v3) = compute_miller_layout(Rect::new(0, 0, 120, 30), true);
        assert!(p3.is_some());
        assert!(v3.is_some());
        assert!(c3.width > 0);

        let (p2, c2, v2) = compute_miller_layout(Rect::new(0, 0, 80, 30), true);
        assert!(p2.is_none());
        assert!(v2.is_some());
        assert!(c2.width > 0);

        let (p1, c1, v1) = compute_miller_layout(Rect::new(0, 0, 55, 30), false);
        assert!(p1.is_none());
        assert!(v1.is_none());
        assert_eq!(c1.width, 55);
    }

    #[test]
    fn csv_preview_formats_quoted_fields_and_header_divider() {
        let csv = "Name,Role,Note\nAlice,Editor,\"Hello, world\"\nBob,Viewer,OK\n";
        let lines = format_csv_preview(csv, 20);
        assert_eq!(lines.len(), 4);
        assert!(lines[1].contains('┼'));
        assert!(lines[2].contains("Hello, world"));
    }
}
