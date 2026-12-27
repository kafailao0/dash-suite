//! Formatted Google Docs terminal renderer: headings + folding, checklists, ordered lists,
//! full `(row_span, col_span)` rich-span box-drawing tables, syntax-highlighted code blocks,
//! rounded Smart Chip pills, inline suggestion diffs, footnotes, inline comment badges,
//! selectable-character masking, Kitty inline image slots, and `quotedFileContent` anchoring.

use std::collections::{HashMap, HashSet};

use dash_ui::terminal::{compute_image_cell_size, HyperlinkRegistry};
use dash_ui::theme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::docs::ast::{
    DocBlock, InlineImageAst, InlineSpan, ParagraphBlock, ParsedDocTab, SmartChipKind,
    SuggestionKind, TableCellAst,
};
use crate::model::DriveComment;
use crate::ui::dashboard::{PILL_LEFT, PILL_RIGHT};

/// Default comfortable prose column width (adjustable via `[` / `]`).
pub const READABLE_BODY_WIDTH: usize = 106;

#[derive(Debug, Clone)]
pub struct RenderedLine {
    pub line: Line<'static>,
    pub plain_text: String,
    /// Per-char mask (`len == plain_text.chars().count()`): `true` iff this char is
    /// selectable document text (false for UI chrome: borders, padding, bullets, fold markers,
    /// comment badges, code rails, image rows).
    pub selectable_char_mask: Vec<bool>,
    pub block_idx: usize,
    /// Source paragraph ID (shared across wrapped lines of the same paragraph for clean yank rejoin).
    pub source_para_id: usize,
    pub heading_crumb: String,
    pub heading_stack: Vec<String>,
    pub is_heading: bool,
    pub heading_level: Option<u8>,
    pub image_object_id: Option<String>,
    /// Row index (`0..image_slot_rows`) within an inline Kitty image slot.
    pub image_row_idx: Option<usize>,
    pub image_slot_cols: Option<usize>,
    pub image_slot_rows: Option<usize>,
}

impl RenderedLine {
    pub fn has_selectable_text(&self) -> bool {
        self.selectable_char_mask.iter().any(|&b| b)
    }

    pub fn first_selectable_col(&self) -> Option<usize> {
        self.selectable_char_mask.iter().position(|&b| b)
    }

    pub fn last_selectable_col(&self) -> Option<usize> {
        self.selectable_char_mask.iter().rposition(|&b| b)
    }

    /// Return only the selectable text of this line (stripping UI chrome).
    pub fn selectable_text(&self) -> String {
        self.plain_text
            .chars()
            .zip(self.selectable_char_mask.iter())
            .filter_map(|(c, &sel)| sel.then_some(c))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct RenderedDoc {
    pub lines: Vec<RenderedLine>,
    /// Maps `block_idx` -> first rendered line index.
    pub block_to_line: HashMap<usize, usize>,
    /// Line ranges occupied by embedded images (`object_id -> (start_line, height_lines)`).
    pub image_slots: HashMap<String, (usize, usize)>,
}

/// Optional rendering parameters for images & inline comment badges.
#[derive(Debug, Clone, Default)]
pub struct RenderDocOptions {
    pub kitty_images_enabled: bool,
    pub cell_px: (u16, u16),
    /// Map of `block_idx -> comment_numbers` to show inline `[ #N]` badges at paragraph/row ends.
    pub block_comment_badges: HashMap<usize, Vec<usize>>,
    /// Map of folded heading `block_idx -> hidden_comment_count` for folded-section rollup.
    pub folded_hidden_comments: HashMap<usize, usize>,
    /// Actual decoded image dimensions `(width_px, height_px)` when available.
    pub loaded_image_dims: HashMap<String, (u32, u32)>,
}

/// Styled segment tagged with whether its characters are selectable document text.
#[derive(Debug, Clone)]
struct MaskedRun {
    text: String,
    style: Style,
    selectable: bool,
}

impl MaskedRun {
    fn text(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
            selectable: true,
        }
    }

    fn chrome(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
            selectable: false,
        }
    }
}

/// Render a [`ParsedDocTab`] to terminal [`RenderedDoc`] lines for the given `width`.
pub fn render_doc_tab(
    tab: &ParsedDocTab,
    width: usize,
    folded_headings: &HashSet<usize>,
    show_suggestions: bool,
    hyperlinks: &mut HyperlinkRegistry,
) -> RenderedDoc {
    render_doc_tab_with_options(
        tab,
        width,
        folded_headings,
        show_suggestions,
        &RenderDocOptions {
            cell_px: (8, 16),
            ..Default::default()
        },
        hyperlinks,
    )
}

/// Render a [`ParsedDocTab`] with full options (Kitty image sizing, inline comment badges,
/// folded-heading comment rollups).
pub fn render_doc_tab_with_options(
    tab: &ParsedDocTab,
    width: usize,
    folded_headings: &HashSet<usize>,
    show_suggestions: bool,
    opts: &RenderDocOptions,
    hyperlinks: &mut HyperlinkRegistry,
) -> RenderedDoc {
    let wrap_width = width.max(24);
    let mut lines = Vec::new();
    let mut block_to_line = HashMap::new();
    let mut image_slots = HashMap::new();

    let mut heading_stack: Vec<(u8, String)> = Vec::new();
    let mut skip_below_level: Option<u8> = None;
    let mut next_para_id = 1usize;

    for (block_idx, block) in tab.blocks.iter().enumerate() {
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

        let stack_titles: Vec<String> = heading_stack.iter().map(|(_, t)| t.clone()).collect();
        let crumb = stack_titles.join(" › ");

        block_to_line.insert(block_idx, lines.len());
        let badges = opts.block_comment_badges.get(&block_idx);

        match block {
            DocBlock::Paragraph(p) => {
                let para_id = next_para_id;
                next_para_id += 1;
                let hidden_comments = opts
                    .folded_hidden_comments
                    .get(&block_idx)
                    .copied()
                    .unwrap_or(0);
                render_paragraph(
                    p,
                    block_idx,
                    para_id,
                    &crumb,
                    &stack_titles,
                    wrap_width,
                    folded_headings.contains(&block_idx),
                    hidden_comments,
                    badges.map(Vec::as_slice).unwrap_or(&[]),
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
                    &mut next_para_id,
                    &crumb,
                    &stack_titles,
                    wrap_width,
                    badges.map(Vec::as_slice).unwrap_or(&[]),
                    show_suggestions,
                    hyperlinks,
                    &mut lines,
                );
            }
            DocBlock::HorizontalRule { .. } => {
                let hr = "─".repeat(wrap_width.saturating_sub(2).max(10));
                let mask = vec![false; hr.chars().count()];
                lines.push(RenderedLine {
                    line: Line::from(Span::styled(
                        hr.clone(),
                        Style::default().fg(theme::MOCHA_SURFACE2),
                    )),
                    plain_text: hr,
                    selectable_char_mask: mask,
                    block_idx,
                    source_para_id: 0,
                    heading_crumb: crumb.clone(),
                    heading_stack: stack_titles.clone(),
                    is_heading: false,
                    heading_level: None,
                    image_object_id: None,
                    image_row_idx: None,
                    image_slot_cols: None,
                    image_slot_rows: None,
                });
                push_blank(&mut lines, block_idx, &crumb, &stack_titles);
            }
            DocBlock::Image { image, .. } => {
                let start_line = lines.len();
                let slot_height = render_image_block(
                    image,
                    block_idx,
                    &crumb,
                    &stack_titles,
                    wrap_width,
                    opts,
                    &mut lines,
                );
                image_slots.insert(image.object_id.clone(), (start_line, slot_height));
            }
        }
    }

    // Footnotes section at end of tab
    if !tab.footnotes.is_empty() {
        let sep = "── Footnotes ──".to_string();
        lines.push(RenderedLine {
            line: Line::from(Span::styled(
                sep.clone(),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::BOLD),
            )),
            plain_text: sep.clone(),
            selectable_char_mask: vec![false; sep.chars().count()],
            block_idx: tab.blocks.len(),
            source_para_id: 0,
            heading_crumb: "Footnotes".to_string(),
            heading_stack: vec!["Footnotes".to_string()],
            is_heading: false,
            heading_level: None,
            image_object_id: None,
            image_row_idx: None,
            image_slot_cols: None,
            image_slot_rows: None,
        });
        for fn_item in &tab.footnotes {
            let para_id = next_para_id;
            next_para_id += 1;
            let prefix = format!("[{}] ", fn_item.number);
            let runs = vec![MaskedRun::text(
                fn_item.text.clone(),
                theme::subtext_style(),
            )];
            let wrapped = wrap_masked_runs(
                &runs,
                &prefix,
                Style::default().fg(theme::MOCHA_MAUVE),
                prefix.width(),
                wrap_width,
            );
            for (spans, plain, mask) in wrapped {
                lines.push(RenderedLine {
                    line: Line::from(spans),
                    plain_text: plain,
                    selectable_char_mask: mask,
                    block_idx: tab.blocks.len(),
                    source_para_id: para_id,
                    heading_crumb: "Footnotes".to_string(),
                    heading_stack: vec!["Footnotes".to_string()],
                    is_heading: false,
                    heading_level: None,
                    image_object_id: None,
                    image_row_idx: None,
                    image_slot_cols: None,
                    image_slot_rows: None,
                });
            }
        }
    }

    if lines.is_empty() {
        let msg = "(Empty document)".to_string();
        lines.push(RenderedLine {
            line: Line::from(Span::styled(msg.clone(), theme::dim_style())),
            plain_text: msg.clone(),
            selectable_char_mask: vec![false; msg.chars().count()],
            block_idx: 0,
            source_para_id: 0,
            heading_crumb: String::new(),
            heading_stack: Vec::new(),
            is_heading: false,
            heading_level: None,
            image_object_id: None,
            image_row_idx: None,
            image_slot_cols: None,
            image_slot_rows: None,
        });
    }

    RenderedDoc {
        lines,
        block_to_line,
        image_slots,
    }
}

/// Convert a paragraph's inline spans into styled [`MaskedRun`]s (shared by body & table cells!).
fn paragraph_inline_runs(
    p: &ParagraphBlock,
    base_style: Style,
    show_suggestions: bool,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<MaskedRun> {
    let checked_item = p
        .bullet
        .as_ref()
        .is_some_and(|b| b.is_checkbox && b.checked);
    let mut runs = Vec::new();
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
                if !show_suggestions && *suggestion == SuggestionKind::Insertion {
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
                if *strikethrough || checked_item {
                    st = st.add_modifier(Modifier::CROSSED_OUT);
                }
                if checked_item {
                    st = st.fg(theme::MOCHA_OVERLAY1);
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
                        // Bold green, NO conflicting selection bg tint
                        st = st.fg(theme::MOCHA_GREEN).add_modifier(Modifier::BOLD);
                    }
                    SuggestionKind::Deletion if show_suggestions => {
                        st = st.fg(theme::MOCHA_RED).add_modifier(Modifier::CROSSED_OUT);
                    }
                    SuggestionKind::Style if show_suggestions => {
                        st = st.fg(theme::MOCHA_TEAL).add_modifier(Modifier::UNDERLINED);
                    }
                    _ => {}
                }

                // Lightweight syntax highlighting inside code blocks while preserving links/diffs
                if p.is_code_block
                    && link_url.is_none()
                    && (*suggestion == SuggestionKind::None || !show_suggestions)
                {
                    runs.extend(highlight_code_runs(text, st));
                } else {
                    runs.push(MaskedRun::text(text.clone(), st));
                }
            }
            InlineSpan::SmartChip(chip) => {
                let chip_bg = theme::MOCHA_SURFACE1;
                let cap_style = Style::default().fg(chip_bg).bg(Color::Reset);
                match chip {
                    SmartChipKind::Person { name, email } => {
                        let handle = if !name.is_empty() { name } else { email };
                        runs.push(MaskedRun::chrome(PILL_LEFT, cap_style));
                        runs.push(MaskedRun::text(
                            format!("@{handle}"),
                            Style::default()
                                .fg(theme::MOCHA_SKY)
                                .bg(chip_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        runs.push(MaskedRun::chrome(PILL_RIGHT, cap_style));
                    }
                    SmartChipKind::RichLink { title, uri } => {
                        let tag = hyperlinks.register(uri.clone());
                        let label = if !title.is_empty() { title } else { uri };
                        runs.push(MaskedRun::chrome(PILL_LEFT, cap_style));
                        runs.push(MaskedRun::chrome(
                            "\u{f0339} ",
                            Style::default().fg(theme::MOCHA_SAPPHIRE).bg(chip_bg),
                        ));
                        runs.push(MaskedRun::text(
                            label.clone(),
                            Style::default()
                                .fg(theme::MOCHA_SAPPHIRE)
                                .bg(chip_bg)
                                .add_modifier(Modifier::UNDERLINED)
                                .underline_color(tag),
                        ));
                        runs.push(MaskedRun::chrome(PILL_RIGHT, cap_style));
                    }
                    SmartChipKind::Date { display } => {
                        runs.push(MaskedRun::chrome(PILL_LEFT, cap_style));
                        runs.push(MaskedRun::chrome(
                            "\u{f00ed} ",
                            Style::default().fg(theme::MOCHA_PEACH).bg(chip_bg),
                        ));
                        runs.push(MaskedRun::text(
                            display.clone(),
                            Style::default().fg(theme::MOCHA_PEACH).bg(chip_bg),
                        ));
                        runs.push(MaskedRun::chrome(PILL_RIGHT, cap_style));
                    }
                    SmartChipKind::Dropdown { value } => {
                        runs.push(MaskedRun::chrome(PILL_LEFT, cap_style));
                        runs.push(MaskedRun::chrome(
                            "▾ ",
                            Style::default().fg(theme::MOCHA_MAUVE).bg(chip_bg),
                        ));
                        runs.push(MaskedRun::text(
                            value.clone(),
                            Style::default()
                                .fg(theme::MOCHA_MAUVE)
                                .bg(chip_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        runs.push(MaskedRun::chrome(PILL_RIGHT, cap_style));
                    }
                }
            }
            InlineSpan::FootnoteRef(num) => {
                runs.push(MaskedRun::chrome(
                    format!("[^{num}]"),
                    Style::default().fg(theme::MOCHA_MAUVE),
                ));
            }
        }
    }
    runs
}

/// Lightweight language-agnostic syntax highlighter for code blocks.
fn highlight_code_runs(text: &str, base: Style) -> Vec<MaskedRun> {
    const KEYWORDS: &[&str] = &[
        "fn", "let", "mut", "pub", "struct", "enum", "impl", "for", "while", "if", "else", "match",
        "return", "async", "await", "use", "mod", "def", "class", "import", "from", "const", "var",
        "function", "true", "false", "null", "None", "Some", "Ok", "Err", "SELECT", "FROM",
        "WHERE", "INSERT", "UPDATE", "DELETE", "CREATE", "TABLE",
    ];
    let mut out = Vec::new();
    let trimmed = text.trim_start();
    if trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with("-- ") {
        out.push(MaskedRun::text(
            text.to_string(),
            base.fg(theme::MOCHA_OVERLAY1)
                .add_modifier(Modifier::ITALIC),
        ));
        return out;
    }

    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut Vec<MaskedRun>| {
        if !buf.is_empty() {
            out.push(MaskedRun::text(std::mem::take(buf), base));
        }
    };

    while i < chars.len() {
        let ch = chars[i];
        // Inline comment `//`
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            flush(&mut buf, &mut out);
            let rest: String = chars[i..].iter().collect();
            out.push(MaskedRun::text(
                rest,
                base.fg(theme::MOCHA_OVERLAY1)
                    .add_modifier(Modifier::ITALIC),
            ));
            return out;
        }
        // String literal
        if ch == '"' || ch == '\'' || ch == '`' {
            flush(&mut buf, &mut out);
            let quote = ch;
            let mut s = String::new();
            s.push(ch);
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                s.push(c);
                i += 1;
                if c == '\\' && i < chars.len() {
                    s.push(chars[i]);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            out.push(MaskedRun::text(s, base.fg(theme::MOCHA_GREEN)));
            continue;
        }
        // Identifier / keyword
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if KEYWORDS.contains(&word.as_str()) {
                flush(&mut buf, &mut out);
                out.push(MaskedRun::text(
                    word,
                    base.fg(theme::MOCHA_MAUVE).add_modifier(Modifier::BOLD),
                ));
            } else {
                buf.push_str(&word);
            }
            continue;
        }
        // Numeric literal
        if ch.is_ascii_digit()
            && (i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_'))
        {
            flush(&mut buf, &mut out);
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            out.push(MaskedRun::text(num, base.fg(theme::MOCHA_PEACH)));
            continue;
        }
        buf.push(ch);
        i += 1;
    }
    flush(&mut buf, &mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn render_paragraph(
    p: &ParagraphBlock,
    block_idx: usize,
    para_id: usize,
    crumb: &str,
    stack_titles: &[String],
    wrap_width: usize,
    is_folded: bool,
    folded_hidden_comments: usize,
    comment_badges: &[usize],
    show_suggestions: bool,
    hyperlinks: &mut HyperlinkRegistry,
    out: &mut Vec<RenderedLine>,
) {
    if p.is_empty() {
        push_blank(out, block_idx, crumb, stack_titles);
        return;
    }

    let (prefix_str, prefix_style, base_style, extra_indent) = if let Some(lvl) = p.heading_level {
        let color = match lvl {
            1 => theme::MOCHA_MAUVE,
            2 => theme::MOCHA_BLUE,
            3 => theme::MOCHA_SAPPHIRE,
            4 => theme::MOCHA_TEAL,
            _ => theme::MOCHA_SUBTEXT1,
        };
        // Folded headings show `  ▸ `; unfolded headings have NO redundant `▾ ` prefix
        let prefix = if is_folded {
            "  ▸ ".to_string()
        } else {
            String::new()
        };
        (
            prefix,
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            if is_folded { 4 } else { 0 },
        )
    } else if p.is_subtitle {
        (
            String::new(),
            Style::default(),
            Style::default()
                .fg(theme::MOCHA_SUBTEXT1)
                .add_modifier(Modifier::ITALIC),
            0usize,
        )
    } else if p.is_code_block {
        (
            "  ▎ ".to_string(),
            Style::default().fg(theme::MOCHA_LAVENDER),
            Style::default().fg(theme::MOCHA_TEXT),
            4usize,
        )
    } else if p.is_quote {
        (
            "  ┃ ".to_string(),
            Style::default().fg(theme::MOCHA_MAUVE),
            Style::default()
                .fg(theme::MOCHA_SUBTEXT1)
                .add_modifier(Modifier::ITALIC),
            4usize,
        )
    } else if let Some(b) = &p.bullet {
        let indent = "  ".repeat(b.nesting_level.min(6));
        let prefix = format!("{indent}{} ", b.marker);
        let cont_indent = prefix.width();
        let bullet_color = if b.is_checkbox {
            if b.checked {
                theme::MOCHA_GREEN
            } else {
                theme::MOCHA_OVERLAY2
            }
        } else {
            theme::MOCHA_PEACH
        };
        (
            prefix,
            Style::default().fg(bullet_color),
            theme::text_style(),
            cont_indent,
        )
    } else {
        (String::new(), Style::default(), theme::text_style(), 0usize)
    };

    let mut runs = paragraph_inline_runs(p, base_style, show_suggestions, hyperlinks);

    if p.heading_level.is_some() && is_folded {
        runs.push(MaskedRun::chrome(
            " [⋯]",
            Style::default().fg(theme::MOCHA_OVERLAY1),
        ));
        if folded_hidden_comments > 0 {
            runs.push(MaskedRun::chrome(
                format!(" [\u{f0e5} {folded_hidden_comments} hidden]"),
                Style::default()
                    .fg(theme::MOCHA_YELLOW)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }

    // Inline `[ #N]` comment badges at paragraph end (non-selectable chrome)
    for &num in comment_badges {
        runs.push(MaskedRun::chrome(
            format!(" [\u{f0e5} #{num}]"),
            Style::default()
                .fg(theme::MOCHA_YELLOW)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let wrapped = wrap_masked_runs(&runs, &prefix_str, prefix_style, extra_indent, wrap_width);
    let first_line_w = wrapped
        .first()
        .map(|(_, plain, _)| plain.width())
        .unwrap_or(0);

    for (idx, (spans, plain, mask)) in wrapped.into_iter().enumerate() {
        out.push(RenderedLine {
            line: Line::from(spans),
            plain_text: plain,
            selectable_char_mask: mask,
            block_idx,
            source_para_id: para_id,
            heading_crumb: crumb.to_string(),
            heading_stack: stack_titles.to_vec(),
            is_heading: idx == 0 && p.heading_level.is_some(),
            heading_level: if idx == 0 { p.heading_level } else { None },
            image_object_id: None,
            image_row_idx: None,
            image_slot_cols: None,
            image_slot_rows: None,
        });
    }

    // Width-matched H1 (`═` MAUVE) and H2 (`─` SURFACE2) underlines
    if p.heading_level == Some(1) && !is_folded {
        let uw = first_line_w.clamp(8, wrap_width);
        let rule = "═".repeat(uw);
        out.push(RenderedLine {
            line: Line::from(Span::styled(
                rule.clone(),
                Style::default().fg(theme::MOCHA_MAUVE),
            )),
            plain_text: rule.clone(),
            selectable_char_mask: vec![false; rule.chars().count()],
            block_idx,
            source_para_id: 0,
            heading_crumb: crumb.to_string(),
            heading_stack: stack_titles.to_vec(),
            is_heading: false,
            heading_level: None,
            image_object_id: None,
            image_row_idx: None,
            image_slot_cols: None,
            image_slot_rows: None,
        });
    } else if p.heading_level == Some(2) && !is_folded {
        let uw = first_line_w.clamp(8, wrap_width);
        let rule = "─".repeat(uw);
        out.push(RenderedLine {
            line: Line::from(Span::styled(
                rule.clone(),
                Style::default().fg(theme::MOCHA_SURFACE2),
            )),
            plain_text: rule.clone(),
            selectable_char_mask: vec![false; rule.chars().count()],
            block_idx,
            source_para_id: 0,
            heading_crumb: crumb.to_string(),
            heading_stack: stack_titles.to_vec(),
            is_heading: false,
            heading_level: None,
            image_object_id: None,
            image_row_idx: None,
            image_slot_cols: None,
            image_slot_rows: None,
        });
    }

    if p.bullet.is_none() && !p.is_code_block {
        push_blank(out, block_idx, crumb, stack_titles);
    }
}

/// Accurate box-drawing junction character given which 4 directions have edges.
pub fn box_junction(up: bool, right: bool, down: bool, left: bool) -> char {
    match (up, right, down, left) {
        (false, true, true, false) => '┌',
        (false, true, true, true) => '┬',
        (false, false, true, true) => '┐',
        (true, true, true, false) => '├',
        (true, true, true, true) => '┼',
        (true, false, true, true) => '┤',
        (true, true, false, false) => '└',
        (true, true, false, true) => '┴',
        (true, false, false, true) => '┘',
        (false, true, false, true) | (false, true, false, false) | (false, false, false, true) => {
            '─'
        }
        (true, false, true, false) | (true, false, false, false) | (false, false, true, false) => {
            '│'
        }
        (false, false, false, false) => ' ',
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellOrigin {
    id: usize,
    orig_r: usize,
    orig_c: usize,
    row_span: usize,
    col_span: usize,
}

#[derive(Debug, Clone)]
struct RenderedCellLines {
    lines: Vec<(Vec<Span<'static>>, String, Vec<bool>)>,
    span_w: usize,
    para_id: usize,
}

#[allow(clippy::too_many_arguments)]
fn render_table(
    rows: &[Vec<TableCellAst>],
    col_count: usize,
    block_idx: usize,
    next_para_id: &mut usize,
    crumb: &str,
    stack_titles: &[String],
    wrap_width: usize,
    comment_badges: &[usize],
    show_suggestions: bool,
    hyperlinks: &mut HyperlinkRegistry,
    out: &mut Vec<RenderedLine>,
) {
    let row_count = rows.len();
    if row_count == 0 || col_count == 0 {
        return;
    }

    // 1. Build full (row_span, col_span) occupancy grid!
    let mut occ: Vec<Vec<Option<CellOrigin>>> = vec![vec![None; col_count]; row_count];
    let mut cell_asts: Vec<&TableCellAst> = Vec::new();
    let mut cell_origins: Vec<CellOrigin> = Vec::new();

    for (r, row) in rows.iter().enumerate() {
        let mut c = 0usize;
        for cell in row {
            while c < col_count && occ[r][c].is_some() {
                c += 1;
            }
            if c >= col_count {
                break;
            }
            let rspan = cell.row_span.max(1).min(row_count - r);
            let cspan = cell.col_span.max(1).min(col_count - c);
            let id = cell_asts.len();
            let origin = CellOrigin {
                id,
                orig_r: r,
                orig_c: c,
                row_span: rspan,
                col_span: cspan,
            };
            cell_asts.push(cell);
            cell_origins.push(origin);
            for occ_row in occ.iter_mut().skip(r).take(rspan) {
                for slot in occ_row.iter_mut().skip(c).take(cspan) {
                    *slot = Some(origin);
                }
            }
            c += cspan;
        }
    }

    // 2. Compute balanced column widths inside `wrap_width`
    let border_overhead = col_count + 1 + col_count * 2;
    let avail = wrap_width
        .saturating_sub(border_overhead)
        .max(col_count * 4);
    let mut col_widths = vec![4usize; col_count];
    for (idx, origin) in cell_origins.iter().enumerate() {
        if origin.col_span == 1 {
            let max_line_w = cell_asts[idx]
                .plain_text(show_suggestions)
                .lines()
                .map(UnicodeWidthStr::width)
                .max()
                .unwrap_or(0);
            col_widths[origin.orig_c] = col_widths[origin.orig_c].max(max_line_w.clamp(4, 38));
        }
    }
    let total_w: usize = col_widths.iter().sum();
    if total_w > avail {
        for w in &mut col_widths {
            *w = ((*w * avail) / total_w.max(1)).max(4);
        }
    }

    // 3. Render rich inline spans for every unique cell (NEVER calling cell.plain_text()!)
    let mut rendered_cells: Vec<RenderedCellLines> = Vec::with_capacity(cell_asts.len());
    for (idx, origin) in cell_origins.iter().enumerate() {
        let cell = cell_asts[idx];
        let span_w: usize = col_widths[origin.orig_c..origin.orig_c + origin.col_span]
            .iter()
            .sum::<usize>()
            + (origin.col_span - 1) * 3;
        let base_style = if origin.orig_r == 0 {
            Style::default()
                .fg(theme::MOCHA_BLUE)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::text_style()
        };
        let para_id = *next_para_id;
        *next_para_id += 1;

        let mut cell_lines: Vec<(Vec<Span<'static>>, String, Vec<bool>)> = Vec::new();
        for p in &cell.paragraphs {
            let (prefix, prefix_style, cont_indent) = if let Some(b) = &p.bullet {
                let ind = "  ".repeat(b.nesting_level.min(3));
                let pref = format!("{ind}{} ", b.marker);
                let col = if b.is_checkbox {
                    if b.checked {
                        theme::MOCHA_GREEN
                    } else {
                        theme::MOCHA_OVERLAY2
                    }
                } else {
                    theme::MOCHA_PEACH
                };
                let ci = pref.width();
                (pref, Style::default().fg(col), ci)
            } else {
                (String::new(), Style::default(), 0)
            };
            let runs = paragraph_inline_runs(p, base_style, show_suggestions, hyperlinks);
            if runs.is_empty() && prefix.is_empty() {
                continue;
            }
            let wrapped =
                wrap_masked_runs(&runs, &prefix, prefix_style, cont_indent, span_w.max(2));
            cell_lines.extend(wrapped);
        }
        if cell_lines.is_empty() {
            cell_lines.push((Vec::new(), String::new(), Vec::new()));
        }
        rendered_cells.push(RenderedCellLines {
            lines: cell_lines,
            span_w,
            para_id,
        });
    }

    // 4. Compute row heights so vertically merged cells flow cleanly across their spanned rows
    let mut row_heights = vec![1usize; row_count];
    for (idx, origin) in cell_origins.iter().enumerate() {
        if origin.row_span == 1 {
            row_heights[origin.orig_r] =
                row_heights[origin.orig_r].max(rendered_cells[idx].lines.len().max(1));
        }
    }
    for (idx, origin) in cell_origins.iter().enumerate() {
        if origin.row_span > 1 {
            let need = rendered_cells[idx].lines.len();
            // Total available visual lines across spanned rows = sum(row_heights) + (row_span - 1) border lines!
            let spanned_h: usize = row_heights[origin.orig_r..origin.orig_r + origin.row_span]
                .iter()
                .sum::<usize>()
                + (origin.row_span - 1);
            if need > spanned_h {
                row_heights[origin.orig_r + origin.row_span - 1] += need - spanned_h;
            }
        }
    }

    // Helper: does horizontal boundary `hr` (0..=row_count) at column `c` have a horizontal line?
    let has_h_edge = |hr: usize, c: usize| -> bool {
        if hr == 0 || hr == row_count {
            return true;
        }
        match (occ[hr - 1][c], occ[hr][c]) {
            (Some(a), Some(b)) => a.id != b.id,
            _ => true,
        }
    };
    // Helper: does vertical boundary `vc` (0..=col_count) at row `r` have a vertical line?
    let has_v_edge = |r: usize, vc: usize| -> bool {
        if vc == 0 || vc == col_count {
            return true;
        }
        match (occ[r][vc - 1], occ[r][vc]) {
            (Some(a), Some(b)) => a.id != b.id,
            _ => true,
        }
    };

    // Track per-cell vertical line cursor as we emit rows (flowing vertically merged cell content smoothly!)
    let mut cell_line_cursor = vec![0usize; cell_asts.len()];

    let emit_border_row =
        |hr: usize, cell_line_cursor: &mut [usize], out: &mut Vec<RenderedLine>| {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut plain = String::new();
            let mut mask: Vec<bool> = Vec::new();

            let mut c = 0usize;
            while c <= col_count {
                let up = hr > 0 && has_v_edge(hr - 1, c);
                let down = hr < row_count && has_v_edge(hr, c);
                let left = c > 0 && has_h_edge(hr, c - 1);
                let right = c < col_count && has_h_edge(hr, c);
                let jch = box_junction(up, right, down, left);
                spans.push(Span::styled(jch.to_string(), theme::border_style()));
                plain.push(jch);
                mask.push(false);

                if c == col_count {
                    break;
                }

                if has_h_edge(hr, c) {
                    let seg = "─".repeat(col_widths[c] + 2);
                    spans.push(Span::styled(seg.clone(), theme::border_style()));
                    plain.push_str(&seg);
                    mask.extend(std::iter::repeat_n(false, seg.chars().count()));
                    c += 1;
                } else if let Some(origin) = occ[hr][c] {
                    // Interior of a vertically merged cell! Flow its next line right through the suppressed divider!
                    let rc = &rendered_cells[origin.id];
                    let li = cell_line_cursor[origin.id];
                    cell_line_cursor[origin.id] += 1;
                    push_cell_slice(&mut spans, &mut plain, &mut mask, rc, li);
                    c = origin.orig_c + origin.col_span;
                } else {
                    let seg = " ".repeat(col_widths[c] + 2);
                    spans.push(Span::raw(seg.clone()));
                    plain.push_str(&seg);
                    mask.extend(std::iter::repeat_n(false, seg.chars().count()));
                    c += 1;
                }
            }

            out.push(RenderedLine {
                line: Line::from(spans),
                plain_text: plain,
                selectable_char_mask: mask,
                block_idx,
                source_para_id: 0,
                heading_crumb: crumb.to_string(),
                heading_stack: stack_titles.to_vec(),
                is_heading: false,
                heading_level: None,
                image_object_id: None,
                image_row_idx: None,
                image_slot_cols: None,
                image_slot_rows: None,
            });
        };

    emit_border_row(0, &mut cell_line_cursor, out);

    for r in 0..row_count {
        let rh = row_heights[r];
        for line_i in 0..rh {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut plain = String::new();
            let mut mask: Vec<bool> = Vec::new();
            let mut row_para_id = 0usize;

            let mut c = 0usize;
            while c < col_count {
                spans.push(Span::styled("│", theme::border_style()));
                plain.push('│');
                mask.push(false);

                if let Some(origin) = occ[r][c] {
                    let rc = &rendered_cells[origin.id];
                    if row_para_id == 0 {
                        row_para_id = rc.para_id;
                    }
                    let li = cell_line_cursor[origin.id];
                    cell_line_cursor[origin.id] += 1;
                    push_cell_slice(&mut spans, &mut plain, &mut mask, rc, li);
                    c = origin.orig_c + origin.col_span;
                } else {
                    let pad = " ".repeat(col_widths[c] + 2);
                    spans.push(Span::raw(pad.clone()));
                    plain.push_str(&pad);
                    mask.extend(std::iter::repeat_n(false, pad.chars().count()));
                    c += 1;
                }
            }
            spans.push(Span::styled("│", theme::border_style()));
            plain.push('│');
            mask.push(false);

            // Attach table-level inline comment badges at the end of the first content row
            if r == 0 && line_i == 0 {
                for &num in comment_badges {
                    let btxt = format!(" [\u{f0e5} #{num}]");
                    spans.push(Span::styled(
                        btxt.clone(),
                        Style::default()
                            .fg(theme::MOCHA_YELLOW)
                            .add_modifier(Modifier::BOLD),
                    ));
                    plain.push_str(&btxt);
                    mask.extend(std::iter::repeat_n(false, btxt.chars().count()));
                }
            }

            out.push(RenderedLine {
                line: Line::from(spans),
                plain_text: plain,
                selectable_char_mask: mask,
                block_idx,
                source_para_id: row_para_id,
                heading_crumb: crumb.to_string(),
                heading_stack: stack_titles.to_vec(),
                is_heading: false,
                heading_level: None,
                image_object_id: None,
                image_row_idx: None,
                image_slot_cols: None,
                image_slot_rows: None,
            });
        }

        emit_border_row(r + 1, &mut cell_line_cursor, out);
    }

    push_blank(out, block_idx, crumb, stack_titles);
}

fn push_cell_slice(
    spans: &mut Vec<Span<'static>>,
    plain: &mut String,
    mask: &mut Vec<bool>,
    rc: &RenderedCellLines,
    line_idx: usize,
) {
    // Leading 1-space padding (non-selectable chrome)
    spans.push(Span::raw(" "));
    plain.push(' ');
    mask.push(false);

    let used_w = if let Some((c_spans, c_plain, c_mask)) = rc.lines.get(line_idx) {
        for sp in c_spans {
            spans.push(sp.clone());
        }
        plain.push_str(c_plain);
        mask.extend(c_mask.iter().copied());
        c_plain.width()
    } else {
        0
    };

    let pad = rc.span_w.saturating_sub(used_w) + 1;
    let pad_str = " ".repeat(pad);
    spans.push(Span::raw(pad_str.clone()));
    plain.push_str(&pad_str);
    mask.extend(std::iter::repeat_n(false, pad));
}

fn render_image_block(
    image: &InlineImageAst,
    block_idx: usize,
    crumb: &str,
    stack_titles: &[String],
    wrap_width: usize,
    opts: &RenderDocOptions,
    out: &mut Vec<RenderedLine>,
) -> usize {
    let (img_w_px, img_h_px) = opts
        .loaded_image_dims
        .get(&image.object_id)
        .copied()
        .unwrap_or_else(|| {
            (
                (image.width_pt * 1.333).max(64.0) as u32,
                (image.height_pt * 1.333).max(48.0) as u32,
            )
        });

    if !opts.kitty_images_enabled {
        // Clean 1-line italic placeholder on non-Kitty terminals
        let label = format!(" \u{f02e9} [image {img_w_px}×{img_h_px}]");
        out.push(RenderedLine {
            line: Line::from(Span::styled(
                label.clone(),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::ITALIC),
            )),
            plain_text: label.clone(),
            selectable_char_mask: vec![false; label.chars().count()],
            block_idx,
            source_para_id: 0,
            heading_crumb: crumb.to_string(),
            heading_stack: stack_titles.to_vec(),
            is_heading: false,
            heading_level: None,
            image_object_id: Some(image.object_id.clone()),
            image_row_idx: Some(0),
            image_slot_cols: None,
            image_slot_rows: Some(1),
        });
        push_blank(out, block_idx, crumb, stack_titles);
        return 1;
    }

    // Aspect-preserving Kitty Unicode placeholder slot (no 11-row bordered box!)
    let max_cols = wrap_width.clamp(16, 72) as u16;
    let max_rows = 22u16;
    let cell_px = if opts.cell_px.0 > 0 && opts.cell_px.1 > 0 {
        opts.cell_px
    } else {
        (8, 16)
    };
    let (cols, rows) = compute_image_cell_size(img_w_px, img_h_px, max_cols, max_rows, cell_px);
    let slot_rows = usize::from(rows.max(2));
    let slot_cols = usize::from(cols.max(4));

    let loading_label = if opts.loaded_image_dims.contains_key(&image.object_id) {
        String::new()
    } else {
        format!(" \u{f02e9} Loading image ({img_w_px}×{img_h_px})...")
    };

    for r in 0..slot_rows {
        let text = if r == 0 && !loading_label.is_empty() {
            loading_label.clone()
        } else {
            String::new()
        };
        let mask = vec![false; text.chars().count()];
        out.push(RenderedLine {
            line: Line::from(Span::styled(
                text.clone(),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::ITALIC),
            )),
            plain_text: text,
            selectable_char_mask: mask,
            block_idx,
            source_para_id: 0,
            heading_crumb: crumb.to_string(),
            heading_stack: stack_titles.to_vec(),
            is_heading: false,
            heading_level: None,
            image_object_id: Some(image.object_id.clone()),
            image_row_idx: Some(r),
            image_slot_cols: Some(slot_cols),
            image_slot_rows: Some(slot_rows),
        });
    }
    push_blank(out, block_idx, crumb, stack_titles);
    slot_rows
}

fn push_blank(out: &mut Vec<RenderedLine>, block_idx: usize, crumb: &str, stack_titles: &[String]) {
    out.push(RenderedLine {
        line: Line::from(""),
        plain_text: String::new(),
        selectable_char_mask: Vec::new(),
        block_idx,
        source_para_id: 0,
        heading_crumb: crumb.to_string(),
        heading_stack: stack_titles.to_vec(),
        is_heading: false,
        heading_level: None,
        image_object_id: None,
        image_row_idx: None,
        image_slot_cols: None,
        image_slot_rows: None,
    });
}

fn wrap_masked_runs(
    runs: &[MaskedRun],
    first_prefix: &str,
    prefix_style: Style,
    cont_indent: usize,
    width: usize,
) -> Vec<(Vec<Span<'static>>, String, Vec<bool>)> {
    let mut result = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_plain = String::new();
    let mut cur_mask: Vec<bool> = Vec::new();
    let mut cur_w = 0usize;

    if !first_prefix.is_empty() {
        cur_spans.push(Span::styled(first_prefix.to_string(), prefix_style));
        cur_plain.push_str(first_prefix);
        cur_mask.extend(std::iter::repeat_n(false, first_prefix.chars().count()));
        cur_w = first_prefix.width();
    }

    let eff_indent = cont_indent.min(width / 3);
    let indent_str = " ".repeat(eff_indent);

    let push_cont_indent = |spans: &mut Vec<Span<'static>>,
                            plain: &mut String,
                            mask: &mut Vec<bool>,
                            w: &mut usize| {
        *w = indent_str.len();
        if !indent_str.is_empty() {
            spans.push(Span::raw(indent_str.clone()));
            plain.push_str(&indent_str);
            mask.extend(std::iter::repeat_n(false, indent_str.len()));
        }
    };

    for run in runs {
        for raw_segment in run
            .text
            .split_inclusive(|c: char| c.is_whitespace() || c == '\n')
        {
            if raw_segment == "\n" {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                    std::mem::take(&mut cur_mask),
                ));
                push_cont_indent(&mut cur_spans, &mut cur_plain, &mut cur_mask, &mut cur_w);
                continue;
            }
            let seg = raw_segment.trim_end_matches('\n');
            let seg_w = seg.width();
            if cur_w > eff_indent && cur_w + seg_w > width {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                    std::mem::take(&mut cur_mask),
                ));
                push_cont_indent(&mut cur_spans, &mut cur_plain, &mut cur_mask, &mut cur_w);
                let trimmed = seg.trim_start();
                if !trimmed.is_empty() {
                    push_segment_with_hard_wrap(
                        trimmed,
                        run.style,
                        run.selectable,
                        width,
                        &indent_str,
                        &mut cur_spans,
                        &mut cur_plain,
                        &mut cur_mask,
                        &mut cur_w,
                        &mut result,
                    );
                }
            } else {
                push_segment_with_hard_wrap(
                    seg,
                    run.style,
                    run.selectable,
                    width,
                    &indent_str,
                    &mut cur_spans,
                    &mut cur_plain,
                    &mut cur_mask,
                    &mut cur_w,
                    &mut result,
                );
            }
            if raw_segment.ends_with('\n') {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                    std::mem::take(&mut cur_mask),
                ));
                push_cont_indent(&mut cur_spans, &mut cur_plain, &mut cur_mask, &mut cur_w);
            }
        }
    }

    if !cur_spans.is_empty() || result.is_empty() {
        result.push((cur_spans, cur_plain, cur_mask));
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn push_segment_with_hard_wrap(
    seg: &str,
    style: Style,
    selectable: bool,
    width: usize,
    indent_str: &str,
    cur_spans: &mut Vec<Span<'static>>,
    cur_plain: &mut String,
    cur_mask: &mut Vec<bool>,
    cur_w: &mut usize,
    result: &mut Vec<(Vec<Span<'static>>, String, Vec<bool>)>,
) {
    let seg_w = seg.width();
    if *cur_w + seg_w <= width || seg_w <= 1 {
        cur_spans.push(Span::styled(seg.to_string(), style));
        cur_plain.push_str(seg);
        cur_mask.extend(std::iter::repeat_n(selectable, seg.chars().count()));
        *cur_w += seg_w;
        return;
    }
    // Hard-break long tokens (e.g. long URLs or narrow table cells) cleanly at char boundaries
    let mut chunk = String::new();
    for ch in seg.chars() {
        let cw = ch.width().unwrap_or(0);
        if *cur_w + cw > width && (!chunk.is_empty() || !cur_spans.is_empty()) {
            if !chunk.is_empty() {
                cur_spans.push(Span::styled(chunk.clone(), style));
                cur_plain.push_str(&chunk);
                cur_mask.extend(std::iter::repeat_n(selectable, chunk.chars().count()));
                chunk.clear();
            }
            result.push((
                std::mem::take(cur_spans),
                std::mem::take(cur_plain),
                std::mem::take(cur_mask),
            ));
            *cur_w = indent_str.len();
            if !indent_str.is_empty() {
                cur_spans.push(Span::raw(indent_str.to_string()));
                cur_plain.push_str(indent_str);
                cur_mask.extend(std::iter::repeat_n(false, indent_str.len()));
            }
        }
        chunk.push(ch);
        *cur_w += cw;
    }
    if !chunk.is_empty() {
        cur_spans.push(Span::styled(chunk.clone(), style));
        cur_plain.push_str(&chunk);
        cur_mask.extend(std::iter::repeat_n(selectable, chunk.chars().count()));
    }
}

/// Match Drive API v3 comments against rendered document lines using `quotedFileContent`.
pub fn anchor_comments_to_lines(
    comments: &[DriveComment],
    rendered: &RenderedDoc,
) -> HashMap<String, usize> {
    let mut anchors = HashMap::new();
    if rendered.lines.is_empty() {
        return anchors;
    }

    let norm_lines: Vec<String> = rendered
        .lines
        .iter()
        .map(|l| normalize_ws(&l.selectable_text()))
        .collect();

    for comment in comments {
        let Some(quoted) = comment.quoted_text() else {
            continue;
        };
        let needle = normalize_ws(quoted);
        if needle.len() < 2 {
            continue;
        }

        if let Some(idx) = norm_lines.iter().position(|l| l.contains(&needle)) {
            anchors.insert(comment.id.clone(), idx);
            continue;
        }

        let prefix_needle: String = needle.chars().take(48).collect();
        'window: for i in 0..norm_lines.len() {
            if norm_lines[i].is_empty() {
                continue;
            }
            let end = (i + 3).min(norm_lines.len());
            let joined = norm_lines[i..end].join(" ");
            let matched = joined.contains(&needle)
                || (prefix_needle.len() >= 10 && joined.contains(&prefix_needle));
            if matched {
                // Ensure the match actually begins on line `i` rather than strictly inside `i+1..end`
                let rest_joined = if i + 1 < end {
                    norm_lines[i + 1..end].join(" ")
                } else {
                    String::new()
                };
                let rest_matched = rest_joined.contains(&needle)
                    || (prefix_needle.len() >= 10 && rest_joined.contains(&prefix_needle));
                if !rest_matched {
                    anchors.insert(comment.id.clone(), i);
                    break 'window;
                }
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

    #[test]
    fn table_rowspan_colspan_preserves_rich_spans_and_masks_borders() {
        let json = r#"{
          "documentId": "t1",
          "title": "Table Doc",
          "body": {
            "content": [
              {
                "startIndex": 1, "endIndex": 100,
                "table": {
                  "rows": 2, "columns": 2,
                  "tableRows": [
                    {
                      "tableCells": [
                        {
                          "tableCellStyle": { "rowSpan": 2, "columnSpan": 1 },
                          "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "Merged\n", "textStyle": { "bold": true } } }] } }]
                        },
                        {
                          "tableCellStyle": { "rowSpan": 1, "columnSpan": 1 },
                          "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "Top Right\n", "textStyle": { "link": { "url": "https://example.com" } } } }] } }]
                        }
                      ]
                    },
                    {
                      "tableCells": [
                        {
                          "tableCellStyle": { "rowSpan": 1, "columnSpan": 1 },
                          "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "Bottom Right\n" } }] } }]
                        }
                      ]
                    }
                  ]
                }
              }
            ]
          }
        }"#;
        let doc: GoogleDocument = serde_json::from_str(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&doc);
        let mut links = HyperlinkRegistry::new();
        let rendered = render_doc_tab(&parsed.tabs[0], 60, &HashSet::new(), true, &mut links);

        // OSC 8 link inside table cell must be preserved!
        assert!(
            !links.is_empty(),
            "expected link inside table cell to register OSC 8"
        );
        // Verify border line between row 0 and row 1 does NOT split the vertically merged col 0!
        let mid_line = &rendered.lines[2];
        assert!(
            mid_line.plain_text.contains('├') && mid_line.plain_text.contains('┤'),
            "expected right-column divider junction in merged table row: {:?}",
            mid_line.plain_text
        );
        // Verify table border chars are masked non-selectable
        let row0 = &rendered.lines[1];
        assert!(
            !row0.selectable_char_mask[0],
            "left │ must be non-selectable"
        );
        assert!(row0.selectable_text().contains("Merged"));
        assert!(row0.selectable_text().contains("Top Right"));
    }
}
