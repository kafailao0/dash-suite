//! Formatted Google Docs terminal renderer: headings + folding, lists, merged box-drawing
//! tables, code blocks, Smart Chip pills, inline suggestion diffs, sticky section breadcrumbs,
//! OSC 8 links, and `quotedFileContent` comment anchoring.

use std::collections::{HashMap, HashSet};

use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::docs::ast::{
    DocBlock, InlineImageAst, InlineSpan, ParagraphBlock, ParsedDocTab, SmartChipKind,
    SuggestionKind, TableCellAst,
};
use crate::model::DriveComment;

#[derive(Debug, Clone)]
pub struct RenderedLine {
    pub line: Line<'static>,
    pub plain_text: String,
    pub block_idx: usize,
    pub heading_crumb: String,
    pub is_heading: bool,
    pub heading_level: Option<u8>,
    pub image_object_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RenderedDoc {
    pub lines: Vec<RenderedLine>,
    /// Maps `block_idx` -> first rendered line index.
    pub block_to_line: HashMap<usize, usize>,
    /// Line ranges occupied by embedded images (`object_id -> (start_line, height_lines)`).
    pub image_slots: HashMap<String, (usize, usize)>,
}

/// Render a [`ParsedDocTab`] to terminal [`RenderedDoc`] lines for the given `width`.
pub fn render_doc_tab(
    tab: &ParsedDocTab,
    width: usize,
    folded_headings: &HashSet<usize>,
    show_suggestions: bool,
    hyperlinks: &mut HyperlinkRegistry,
) -> RenderedDoc {
    let wrap_width = width.max(24);
    let mut lines = Vec::new();
    let mut block_to_line = HashMap::new();
    let mut image_slots = HashMap::new();

    let mut heading_stack: Vec<(u8, String)> = Vec::new();
    let mut skip_below_level: Option<u8> = None;

    for (block_idx, block) in tab.blocks.iter().enumerate() {
        // Heading folding visibility logic
        if let Some(lvl) = block.heading_level() {
            if let Some(fold_lvl) = skip_below_level {
                if lvl <= fold_lvl {
                    skip_below_level = None;
                } else {
                    continue;
                }
            }
            let title = match block {
                DocBlock::Paragraph(p) => p.plain_text(show_suggestions).trim().to_string(),
                _ => String::new(),
            };
            while heading_stack
                .last()
                .map(|(l, _)| *l >= lvl)
                .unwrap_or(false)
            {
                heading_stack.pop();
            }
            if !title.is_empty() {
                heading_stack.push((lvl, title));
            }
            if folded_headings.contains(&block_idx) {
                skip_below_level = Some(lvl);
            }
        } else if skip_below_level.is_some() {
            continue;
        }

        let crumb = heading_stack
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" › ");

        block_to_line.insert(block_idx, lines.len());

        match block {
            DocBlock::Paragraph(p) => {
                render_paragraph(
                    p,
                    block_idx,
                    &crumb,
                    wrap_width,
                    folded_headings.contains(&block_idx),
                    show_suggestions,
                    hyperlinks,
                    &mut lines,
                );
            }
            DocBlock::Table {
                rows, col_count, ..
            } => {
                render_table(
                    rows,
                    *col_count,
                    block_idx,
                    &crumb,
                    wrap_width,
                    show_suggestions,
                    &mut lines,
                );
            }
            DocBlock::HorizontalRule { .. } => {
                let hr = "─".repeat(wrap_width.saturating_sub(2).max(10));
                lines.push(RenderedLine {
                    line: Line::from(Span::styled(hr.clone(), theme::border_style())),
                    plain_text: hr,
                    block_idx,
                    heading_crumb: crumb.clone(),
                    is_heading: false,
                    heading_level: None,
                    image_object_id: None,
                });
                push_blank(&mut lines, block_idx, &crumb);
            }
            DocBlock::Image { image, .. } => {
                let start_line = lines.len();
                let slot_height =
                    render_image_placeholder(image, block_idx, &crumb, wrap_width, &mut lines);
                image_slots.insert(image.object_id.clone(), (start_line, slot_height));
            }
        }
    }

    if lines.is_empty() {
        lines.push(RenderedLine {
            line: Line::from(Span::styled("(Empty document)", theme::dim_style())),
            plain_text: "(Empty document)".to_string(),
            block_idx: 0,
            heading_crumb: String::new(),
            is_heading: false,
            heading_level: None,
            image_object_id: None,
        });
    }

    RenderedDoc {
        lines,
        block_to_line,
        image_slots,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_paragraph(
    p: &ParagraphBlock,
    block_idx: usize,
    crumb: &str,
    wrap_width: usize,
    is_folded: bool,
    show_suggestions: bool,
    hyperlinks: &mut HyperlinkRegistry,
    out: &mut Vec<RenderedLine>,
) {
    if p.is_empty() {
        push_blank(out, block_idx, crumb);
        return;
    }

    let (prefix_str, prefix_style, base_style, extra_indent) = if let Some(lvl) = p.heading_level {
        let fold_glyph = if is_folded { "▸ " } else { "▾ " };
        let (color, hashes) = match lvl {
            1 => (theme::MOCHA_BLUE, "# "),
            2 => (theme::MOCHA_LAVENDER, "## "),
            3 => (theme::MOCHA_SAPPHIRE, "### "),
            4 => (theme::MOCHA_TEAL, "#### "),
            _ => (theme::MOCHA_SUBTEXT1, "##### "),
        };
        (
            format!("{fold_glyph}{hashes}"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            0usize,
        )
    } else if p.is_code_block {
        (
            "│ ".to_string(),
            Style::default().fg(theme::MOCHA_TEAL),
            Style::default()
                .fg(theme::MOCHA_GREEN)
                .bg(theme::TINT_QUOTE_BG),
            2usize,
        )
    } else if p.is_quote {
        (
            "┃ ".to_string(),
            Style::default().fg(theme::MOCHA_MAUVE),
            Style::default()
                .fg(theme::MOCHA_SUBTEXT1)
                .add_modifier(Modifier::ITALIC),
            2usize,
        )
    } else if let Some(b) = &p.bullet {
        let indent = "  ".repeat(b.nesting_level.min(6));
        let prefix = format!("{indent}{} ", b.marker);
        let cont_indent = prefix.width();
        (
            prefix,
            Style::default().fg(theme::MOCHA_PEACH),
            theme::text_style(),
            cont_indent,
        )
    } else {
        (String::new(), Style::default(), theme::text_style(), 0usize)
    };

    // Build styled segments from inline spans
    let mut styled_runs: Vec<(String, Style)> = Vec::new();
    for span in &p.spans {
        match span {
            InlineSpan::Text {
                text,
                bold,
                italic,
                underline,
                strikethrough,
                code,
                link_url,
                suggestion,
                ..
            } => {
                if !show_suggestions && *suggestion == SuggestionKind::Deletion {
                    continue;
                }
                let mut st = base_style;
                if *bold {
                    st = st.add_modifier(Modifier::BOLD);
                }
                if *italic {
                    st = st.add_modifier(Modifier::ITALIC);
                }
                if *underline {
                    st = st.add_modifier(Modifier::UNDERLINED);
                }
                if *strikethrough {
                    st = st.add_modifier(Modifier::CROSSED_OUT);
                }
                if *code && !p.is_code_block {
                    st = Style::default()
                        .fg(theme::MOCHA_GREEN)
                        .bg(theme::MOCHA_SURFACE0);
                }
                if let Some(url) = link_url {
                    let tag = hyperlinks.register(url.clone());
                    st = st
                        .fg(theme::MOCHA_SKY)
                        .add_modifier(Modifier::UNDERLINED)
                        .underline_color(tag);
                }
                match suggestion {
                    SuggestionKind::Insertion if show_suggestions => {
                        st = st
                            .fg(theme::MOCHA_GREEN)
                            .bg(theme::TINT_SELECTION_BG)
                            .add_modifier(Modifier::UNDERLINED);
                    }
                    SuggestionKind::Deletion if show_suggestions => {
                        st = st.fg(theme::MOCHA_RED).add_modifier(Modifier::CROSSED_OUT);
                    }
                    _ => {}
                }
                styled_runs.push((text.clone(), st));
            }
            InlineSpan::SmartChip(chip) => match chip {
                SmartChipKind::Person { name, email } => {
                    let label = if !name.is_empty() {
                        format!(" @{name} ")
                    } else {
                        format!(" @{email} ")
                    };
                    styled_runs.push((
                        label,
                        Style::default()
                            .fg(theme::MOCHA_CRUST)
                            .bg(theme::MOCHA_LAVENDER)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
                SmartChipKind::RichLink { title, uri } => {
                    let tag = hyperlinks.register(uri.clone());
                    let label = if !title.is_empty() {
                        format!(" 󰌹 {title} ")
                    } else {
                        format!(" 󰌹 {uri} ")
                    };
                    styled_runs.push((
                        label,
                        Style::default()
                            .fg(theme::MOCHA_SKY)
                            .bg(theme::MOCHA_SURFACE0)
                            .add_modifier(Modifier::UNDERLINED)
                            .underline_color(tag),
                    ));
                }
                SmartChipKind::Date { display } => {
                    styled_runs.push((
                        format!(" 󰃭 {display} "),
                        Style::default()
                            .fg(theme::MOCHA_YELLOW)
                            .bg(theme::MOCHA_SURFACE0),
                    ));
                }
            },
            InlineSpan::FootnoteRef(num) => {
                styled_runs.push((format!("[^{num}]"), Style::default().fg(theme::MOCHA_MAUVE)));
            }
        }
    }

    let wrapped = wrap_styled_runs(
        &styled_runs,
        &prefix_str,
        prefix_style,
        extra_indent,
        wrap_width,
    );
    for (idx, (spans, plain)) in wrapped.into_iter().enumerate() {
        out.push(RenderedLine {
            line: Line::from(spans),
            plain_text: plain,
            block_idx,
            heading_crumb: crumb.to_string(),
            is_heading: idx == 0 && p.heading_level.is_some(),
            heading_level: if idx == 0 { p.heading_level } else { None },
            image_object_id: None,
        });
    }

    if p.heading_level == Some(1) {
        let rule = "━".repeat(wrap_width.min(64));
        out.push(RenderedLine {
            line: Line::from(Span::styled(
                rule.clone(),
                Style::default().fg(theme::MOCHA_SURFACE1),
            )),
            plain_text: String::new(),
            block_idx,
            heading_crumb: crumb.to_string(),
            is_heading: false,
            heading_level: None,
            image_object_id: None,
        });
    }

    // Add spacing after headings & non-list paragraphs
    if p.bullet.is_none() && !p.is_code_block {
        push_blank(out, block_idx, crumb);
    }
}

fn render_table(
    rows: &[Vec<TableCellAst>],
    col_count: usize,
    block_idx: usize,
    crumb: &str,
    wrap_width: usize,
    show_suggestions: bool,
    out: &mut Vec<RenderedLine>,
) {
    if rows.is_empty() || col_count == 0 {
        return;
    }

    // Compute balanced column widths inside `wrap_width`
    let border_overhead = col_count + 1 + col_count * 2; // vertical bars + 1 space padding per side
    let avail = wrap_width
        .saturating_sub(border_overhead)
        .max(col_count * 4);
    let mut col_widths = vec![4usize; col_count];
    for row in rows {
        let mut c_idx = 0usize;
        for cell in row {
            if c_idx >= col_count {
                break;
            }
            if cell.col_span <= 1 {
                let max_line_w = cell
                    .plain_text(show_suggestions)
                    .lines()
                    .map(UnicodeWidthStr::width)
                    .max()
                    .unwrap_or(0);
                col_widths[c_idx] = col_widths[c_idx].max(max_line_w.clamp(4, 36));
            }
            c_idx += cell.col_span.max(1);
        }
    }
    let total_w: usize = col_widths.iter().sum();
    if total_w > avail {
        for w in &mut col_widths {
            *w = ((*w * avail) / total_w.max(1)).max(4);
        }
    }

    let make_border = |left: &str, mid: &str, right: &str| -> String {
        let mut s = String::from(left);
        for (i, &w) in col_widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            if i + 1 < col_widths.len() {
                s.push_str(mid);
            }
        }
        s.push_str(right);
        s
    };

    let top = make_border("┌", "┬", "┐");
    push_table_border(out, top, block_idx, crumb);

    for (r_idx, row) in rows.iter().enumerate() {
        // Compute logical cells mapped across columns (respecting col_span)
        let mut cell_lines_per_slot: Vec<(Vec<String>, usize, bool)> = Vec::new();
        let mut col_cursor = 0usize;
        for cell in row {
            if col_cursor >= col_count {
                break;
            }
            let span = cell.col_span.max(1).min(col_count - col_cursor);
            let span_width: usize = col_widths[col_cursor..col_cursor + span]
                .iter()
                .sum::<usize>()
                + (span - 1) * 3;
            let text = cell.plain_text(show_suggestions);
            let wrapped = wrap_plain(&text, span_width);
            cell_lines_per_slot.push((wrapped, span_width, r_idx == 0));
            col_cursor += span;
        }
        while col_cursor < col_count {
            cell_lines_per_slot.push((vec![String::new()], col_widths[col_cursor], r_idx == 0));
            col_cursor += 1;
        }

        let max_lines = cell_lines_per_slot
            .iter()
            .map(|(ls, _, _)| ls.len())
            .max()
            .unwrap_or(1)
            .max(1);

        for line_i in 0..max_lines {
            let mut spans = vec![Span::styled("│", theme::border_style())];
            let mut plain = String::from("│");
            for (wrapped, slot_w, is_header) in &cell_lines_per_slot {
                let txt = wrapped.get(line_i).map(String::as_str).unwrap_or("");
                let pad = slot_w.saturating_sub(txt.width());
                let style = if *is_header {
                    Style::default()
                        .fg(theme::MOCHA_LAVENDER)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::text_style()
                };
                spans.push(Span::styled(format!(" {txt}{} ", " ".repeat(pad)), style));
                spans.push(Span::styled("│", theme::border_style()));
                plain.push_str(&format!(" {txt}{} │", " ".repeat(pad)));
            }
            out.push(RenderedLine {
                line: Line::from(spans),
                plain_text: plain,
                block_idx,
                heading_crumb: crumb.to_string(),
                is_heading: false,
                heading_level: None,
                image_object_id: None,
            });
        }

        if r_idx + 1 < rows.len() {
            let mid = make_border("├", "┼", "┤");
            push_table_border(out, mid, block_idx, crumb);
        }
    }

    let bot = make_border("└", "┴", "┘");
    push_table_border(out, bot, block_idx, crumb);
    push_blank(out, block_idx, crumb);
}

fn push_table_border(out: &mut Vec<RenderedLine>, border: String, block_idx: usize, crumb: &str) {
    out.push(RenderedLine {
        line: Line::from(Span::styled(border.clone(), theme::border_style())),
        plain_text: border,
        block_idx,
        heading_crumb: crumb.to_string(),
        is_heading: false,
        heading_level: None,
        image_object_id: None,
    });
}

fn render_image_placeholder(
    image: &InlineImageAst,
    block_idx: usize,
    crumb: &str,
    wrap_width: usize,
    out: &mut Vec<RenderedLine>,
) -> usize {
    let box_w = wrap_width.clamp(24, 54);
    let inner_w = box_w.saturating_sub(2);
    let title = if !image.title.is_empty() {
        image.title.as_str()
    } else if !image.description.is_empty() {
        image.description.as_str()
    } else {
        "Embedded Image"
    };
    let label = format!(
        " 󰋩 {title} ({:.0}×{:.0}pt) [z: zoom] ",
        image.width_pt, image.height_pt
    );
    let clipped: String = label.chars().take(inner_w).collect();
    let pad = inner_w.saturating_sub(clipped.width());

    let top = format!("╭{}╮", "─".repeat(inner_w));
    let mid = format!("│{clipped}{}│", " ".repeat(pad));
    let spacer = format!("│{}│", " ".repeat(inner_w));
    let bot = format!("╰{}╯", "─".repeat(inner_w));

    let slot_lines = 11usize;
    let mut rows_text = vec![top, mid];
    for _ in 0..(slot_lines - 3) {
        rows_text.push(spacer.clone());
    }
    rows_text.push(bot);
    for r in rows_text {
        out.push(RenderedLine {
            line: Line::from(Span::styled(
                r.clone(),
                Style::default().fg(theme::MOCHA_SAPPHIRE),
            )),
            plain_text: r,
            block_idx,
            heading_crumb: crumb.to_string(),
            is_heading: false,
            heading_level: None,
            image_object_id: Some(image.object_id.clone()),
        });
    }
    push_blank(out, block_idx, crumb);
    slot_lines
}

fn push_blank(out: &mut Vec<RenderedLine>, block_idx: usize, crumb: &str) {
    out.push(RenderedLine {
        line: Line::from(""),
        plain_text: String::new(),
        block_idx,
        heading_crumb: crumb.to_string(),
        is_heading: false,
        heading_level: None,
        image_object_id: None,
    });
}

fn wrap_styled_runs(
    runs: &[(String, Style)],
    first_prefix: &str,
    prefix_style: Style,
    cont_indent: usize,
    width: usize,
) -> Vec<(Vec<Span<'static>>, String)> {
    let mut result = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_plain = String::new();
    let mut cur_w = 0usize;

    if !first_prefix.is_empty() {
        cur_spans.push(Span::styled(first_prefix.to_string(), prefix_style));
        cur_plain.push_str(first_prefix);
        cur_w = first_prefix.width();
    }

    let indent_str = " ".repeat(cont_indent.min(width / 3));

    for (text, style) in runs {
        for raw_segment in text.split_inclusive(|c: char| c.is_whitespace() || c == '\n') {
            if raw_segment == "\n" {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                ));
                cur_w = indent_str.len();
                if !indent_str.is_empty() {
                    cur_spans.push(Span::raw(indent_str.clone()));
                    cur_plain.push_str(&indent_str);
                }
                continue;
            }
            let seg = raw_segment.trim_end_matches('\n');
            let seg_w = seg.width();
            if cur_w > cont_indent && cur_w + seg_w > width {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                ));
                cur_w = indent_str.len();
                if !indent_str.is_empty() {
                    cur_spans.push(Span::raw(indent_str.clone()));
                    cur_plain.push_str(&indent_str);
                }
                let trimmed = seg.trim_start();
                if !trimmed.is_empty() {
                    cur_spans.push(Span::styled(trimmed.to_string(), *style));
                    cur_plain.push_str(trimmed);
                    cur_w += trimmed.width();
                }
            } else {
                cur_spans.push(Span::styled(seg.to_string(), *style));
                cur_plain.push_str(seg);
                cur_w += seg_w;
            }
            if raw_segment.ends_with('\n') {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                ));
                cur_w = indent_str.len();
                if !indent_str.is_empty() {
                    cur_spans.push(Span::raw(indent_str.clone()));
                    cur_plain.push_str(&indent_str);
                }
            }
        }
    }

    if !cur_spans.is_empty() || result.is_empty() {
        result.push((cur_spans, cur_plain));
    }
    result
}

fn wrap_plain(text: &str, width: usize) -> Vec<String> {
    let w = width.max(1);
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in raw_line.split_inclusive(' ') {
            let trimmed = word.trim_end_matches(' ');
            let word_w = word.width();
            if cur_w > 0 && cur_w + trimmed.width() > w {
                lines.push(cur.trim_end().to_string());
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
                        lines.push(std::mem::take(&mut cur));
                        cur_w = 0;
                    }
                    cur.push(ch);
                    cur_w += cw;
                }
            }
        }
        if !cur.trim_end().is_empty() {
            lines.push(cur.trim_end().to_string());
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Match Drive API v3 comments against rendered document lines using `quotedFileContent`.
///
/// Returns a map of `comment_id -> anchored_line_index`. Comments whose quoted text cannot
/// be matched cleanly are omitted (falling back to doc-level / unanchored cards).
pub fn anchor_comments_to_lines(
    comments: &[DriveComment],
    rendered: &RenderedDoc,
) -> HashMap<String, usize> {
    let mut anchors = HashMap::new();
    if rendered.lines.is_empty() {
        return anchors;
    }

    // Build normalized line haystack plus a joined sliding haystack for multi-line quotes
    let norm_lines: Vec<String> = rendered
        .lines
        .iter()
        .map(|l| normalize_ws(&l.plain_text))
        .collect();

    for comment in comments {
        let Some(quoted) = comment.quoted_text() else {
            continue;
        };
        let needle = normalize_ws(quoted);
        if needle.len() < 2 {
            continue;
        }

        // 1. Direct single-line match
        if let Some(idx) = norm_lines.iter().position(|l| l.contains(&needle)) {
            anchors.insert(comment.id.clone(), idx);
            continue;
        }

        // 2. Match across 2-3 consecutive lines (for wrapped quotes)
        let prefix_needle: String = needle.chars().take(48).collect();
        'window: for i in 0..norm_lines.len() {
            let end = (i + 3).min(norm_lines.len());
            let joined = norm_lines[i..end].join(" ");
            if joined.contains(&needle)
                || (prefix_needle.len() >= 10 && joined.contains(&prefix_needle))
            {
                anchors.insert(comment.id.clone(), i);
                break 'window;
            }
        }
    }

    anchors
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::ast::ParsedDocument;
    use crate::model::doc::GoogleDocument;
    use crate::model::{CommentAuthor, QuotedFileContent};

    #[test]
    fn anchors_comments_by_quoted_file_content() {
        let json = r#"{
          "documentId": "d1",
          "title": "Plan",
          "body": {
            "content": [
              { "startIndex": 1, "endIndex": 15, "paragraph": { "paragraphStyle": { "namedStyleType": "HEADING_1" }, "elements": [{ "textRun": { "content": "Launch Plan\n" } }] } },
              { "startIndex": 15, "endIndex": 70, "paragraph": { "elements": [{ "textRun": { "content": "We should target zero-downtime migration in Q2.\n" } }] } }
            ]
          }
        }"#;
        let doc: GoogleDocument = serde_json::from_str(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&doc);
        let mut links = HyperlinkRegistry::new();
        let rendered = render_doc_tab(&parsed.tabs[0], 60, &HashSet::new(), true, &mut links);

        let c_match = DriveComment {
            id: "c1".into(),
            author: CommentAuthor::default(),
            content: "Can we aim for Q1?".into(),
            created_time: None,
            modified_time: None,
            resolved: false,
            deleted: false,
            anchor: None,
            quoted_file_content: Some(QuotedFileContent {
                mime_type: "text/plain".into(),
                value: "zero-downtime migration".into(),
            }),
            replies: vec![],
        };
        let c_unmatched = DriveComment {
            id: "c2".into(),
            quoted_file_content: Some(QuotedFileContent {
                mime_type: "text/plain".into(),
                value: "nonexistent text".into(),
            }),
            ..c_match.clone()
        };

        let anchors = anchor_comments_to_lines(&[c_match, c_unmatched], &rendered);
        assert!(anchors.contains_key("c1"));
        assert!(!anchors.contains_key("c2"));
    }
}
