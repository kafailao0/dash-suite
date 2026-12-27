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
    /// Per-char mapping back to `(editor_para_idx, editor_char_idx)` during In-Place WYSIWYG editing.
    pub editor_pos_map: Vec<Option<(usize, usize)>>,
    /// Screen char column slots for empty editable paragraphs / table cells: `(screen_char_col, editor_para_idx)`.
    pub empty_editor_slots: Vec<(usize, usize)>,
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

    /// Return only the selectable text of this line (stripping UI chrome and inserting a space
    /// whenever crossing a `'│'` table cell border so adjacent cells never concatenate).
    pub fn selectable_text(&self) -> String {
        let mut out = String::new();
        let mut crossed_border = false;
        for (ch, &sel) in self
            .plain_text
            .chars()
            .zip(self.selectable_char_mask.iter())
        {
            if sel {
                if crossed_border && !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                crossed_border = false;
                out.push(ch);
            } else if ch == '│' && !out.is_empty() {
                crossed_border = true;
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct RenderedDoc {
    pub lines: Vec<RenderedLine>,
    /// Maps `block_idx` -> first rendered line index.
    pub block_to_line: HashMap<usize, usize>,
    /// Line ranges occupied by embedded images (`object_id -> (start_line, height_lines)`).
    pub image_slots: HashMap<String, (usize, usize)>,
    /// Computed column widths per table `stable_id` (captured when entering Edit Mode to lock widths).
    pub computed_table_col_widths: HashMap<i64, Vec<usize>>,
}

/// Optional rendering parameters for images, inline comment badges, locked table widths & WYSIWYG edit mapping.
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
    /// Locked column widths per table `stable_id` so columns never jitter while typing in Edit Mode.
    pub locked_table_col_widths: HashMap<i64, Vec<usize>>,
    /// Mapping from materialized block/cell key (`"b:{idx}"` / `"t:{b}:{r}:{c}:{p}"`) -> `editor_para_idx`.
    pub editor_para_map: HashMap<String, usize>,
}

/// Styled segment tagged with whether its characters are selectable document text and optional
/// `(editor_para_idx, editor_char_idx)` positions for In-Place WYSIWYG editing.
#[derive(Debug, Clone)]
struct MaskedRun {
    text: String,
    style: Style,
    selectable: bool,
    editor_positions: Vec<Option<(usize, usize)>>,
}

impl MaskedRun {
    fn text(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
            selectable: true,
            editor_positions: Vec::new(),
        }
    }

    fn text_mapped(
        text: impl Into<String>,
        style: Style,
        editor_pos: Option<(usize, usize)>,
    ) -> Self {
        let s = text.into();
        let editor_positions = match editor_pos {
            Some((pi, start_c)) => (0..s.chars().count())
                .map(|off| Some((pi, start_c + off)))
                .collect(),
            None => Vec::new(),
        };
        Self {
            text: s,
            style,
            selectable: true,
            editor_positions,
        }
    }

    fn atomic_mapped(
        text: impl Into<String>,
        style: Style,
        selectable: bool,
        editor_pos: Option<(usize, usize)>,
    ) -> Self {
        let s = text.into();
        let editor_positions = match editor_pos {
            Some(pos) => vec![Some(pos); s.chars().count()],
            None => Vec::new(),
        };
        Self {
            text: s,
            style,
            selectable,
            editor_positions,
        }
    }

    fn chrome(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
            selectable: false,
            editor_positions: Vec::new(),
        }
    }
}

type WrappedLineTuple = (
    Vec<Span<'static>>,
    String,
    Vec<bool>,
    Vec<Option<(usize, usize)>>,
);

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
    let mut computed_table_col_widths = HashMap::new();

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
                let editor_para_idx = opts.editor_para_map.get(&format!("b:{block_idx}")).copied();
                render_paragraph(
                    p,
                    block_idx,
                    para_id,
                    editor_para_idx,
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
                rows,
                col_count,
                stable_id,
                ..
            } => {
                let widths = render_table(
                    rows,
                    *col_count,
                    *stable_id,
                    block_idx,
                    &mut next_para_id,
                    &crumb,
                    &stack_titles,
                    wrap_width,
                    badges.map(Vec::as_slice).unwrap_or(&[]),
                    show_suggestions,
                    opts,
                    hyperlinks,
                    &mut lines,
                );
                if !widths.is_empty() {
                    computed_table_col_widths.insert(*stable_id, widths);
                }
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
                    editor_pos_map: Vec::new(),
                    empty_editor_slots: Vec::new(),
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
            editor_pos_map: Vec::new(),
            empty_editor_slots: Vec::new(),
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
            for (spans, plain, mask, epos) in wrapped {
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
                    editor_pos_map: epos,
                    empty_editor_slots: Vec::new(),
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
            editor_pos_map: Vec::new(),
            empty_editor_slots: Vec::new(),
        });
    }

    RenderedDoc {
        lines,
        block_to_line,
        image_slots,
        computed_table_col_widths,
    }
}

/// Convert a paragraph's inline spans into styled [`MaskedRun`]s (shared by body & table cells!).
fn paragraph_inline_runs(
    p: &ParagraphBlock,
    base_style: Style,
    show_suggestions: bool,
    editor_para_idx: Option<usize>,
    hyperlinks: &mut HyperlinkRegistry,
) -> Vec<MaskedRun> {
    let checked_item = p
        .bullet
        .as_ref()
        .is_some_and(|b| b.is_checkbox && b.checked);
    let mut runs = Vec::new();
    let mut char_cursor = 0usize;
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
                let start_c = char_cursor;
                let is_sugg_ins = *suggestion == SuggestionKind::Insertion;
                if is_sugg_ins {
                    // `EditableParagraph::from_ast` represents each non-empty suggested insertion
                    // as a single `\u{FFFC}` atomic sentinel, so always advance by 1 char even
                    // when `show_suggestions` is false to keep `editor_pos_map` exact!
                    if !text.is_empty() {
                        char_cursor += 1;
                    }
                    if !show_suggestions {
                        continue;
                    }
                } else {
                    char_cursor += text.chars().count();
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

                if is_sugg_ins {
                    let atom_pos = if text.is_empty() {
                        None
                    } else {
                        editor_para_idx.map(|pi| (pi, start_c))
                    };
                    runs.push(MaskedRun::atomic_mapped(text.clone(), st, true, atom_pos));
                    continue;
                }

                let ep_pos = editor_para_idx.map(|pi| (pi, start_c));

                if p.is_code_block
                    && link_url.is_none()
                    && (*suggestion == SuggestionKind::None || !show_suggestions)
                {
                    let mut sub_off = start_c;
                    for mut hr in highlight_code_runs(text, st) {
                        let hlen = hr.text.chars().count();
                        if let Some(pi) = editor_para_idx {
                            hr.editor_positions =
                                (0..hlen).map(|o| Some((pi, sub_off + o))).collect();
                        }
                        sub_off += hlen;
                        runs.push(hr);
                    }
                } else {
                    runs.push(MaskedRun::text_mapped(text.clone(), st, ep_pos));
                }
            }
            InlineSpan::SmartChip(chip) => {
                let atom_pos = editor_para_idx.map(|pi| (pi, char_cursor));
                char_cursor += 1;
                let chip_bg = theme::MOCHA_SURFACE1;
                let cap_style = Style::default().fg(chip_bg).bg(Color::Reset);
                match chip {
                    SmartChipKind::Person { name, email } => {
                        let handle = if !name.is_empty() { name } else { email };
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_LEFT, cap_style, false, atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            format!("@{handle}"),
                            Style::default()
                                .fg(theme::MOCHA_SKY)
                                .bg(chip_bg)
                                .add_modifier(Modifier::BOLD),
                            true,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_RIGHT, cap_style, false, atom_pos,
                        ));
                    }
                    SmartChipKind::RichLink { title, uri } => {
                        let tag = hyperlinks.register(uri.clone());
                        let label = if !title.is_empty() { title } else { uri };
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_LEFT, cap_style, false, atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            "\u{f0339} ",
                            Style::default().fg(theme::MOCHA_SAPPHIRE).bg(chip_bg),
                            false,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            label.clone(),
                            Style::default()
                                .fg(theme::MOCHA_SAPPHIRE)
                                .bg(chip_bg)
                                .add_modifier(Modifier::UNDERLINED)
                                .underline_color(tag),
                            true,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_RIGHT, cap_style, false, atom_pos,
                        ));
                    }
                    SmartChipKind::Date { display } => {
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_LEFT, cap_style, false, atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            "\u{f00ed} ",
                            Style::default().fg(theme::MOCHA_PEACH).bg(chip_bg),
                            false,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            display.clone(),
                            Style::default().fg(theme::MOCHA_PEACH).bg(chip_bg),
                            true,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_RIGHT, cap_style, false, atom_pos,
                        ));
                    }
                    SmartChipKind::Dropdown { value } => {
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_LEFT, cap_style, false, atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            "▾ ",
                            Style::default().fg(theme::MOCHA_MAUVE).bg(chip_bg),
                            false,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            value.clone(),
                            Style::default()
                                .fg(theme::MOCHA_MAUVE)
                                .bg(chip_bg)
                                .add_modifier(Modifier::BOLD),
                            true,
                            atom_pos,
                        ));
                        runs.push(MaskedRun::atomic_mapped(
                            PILL_RIGHT, cap_style, false, atom_pos,
                        ));
                    }
                }
            }
            InlineSpan::FootnoteRef(num) => {
                let atom_pos = editor_para_idx.map(|pi| (pi, char_cursor));
                char_cursor += 1;
                runs.push(MaskedRun::atomic_mapped(
                    format!("[^{num}]"),
                    Style::default().fg(theme::MOCHA_MAUVE),
                    false,
                    atom_pos,
                ));
            }
            InlineSpan::InlineImage(img) => {
                let atom_pos = editor_para_idx.map(|pi| (pi, char_cursor));
                char_cursor += 1;
                let chip_bg = theme::MOCHA_SURFACE1;
                let cap_style = Style::default().fg(chip_bg).bg(Color::Reset);
                let label = if !img.title.is_empty() {
                    img.title.clone()
                } else {
                    "image".to_string()
                };
                runs.push(MaskedRun::atomic_mapped(
                    PILL_LEFT, cap_style, false, atom_pos,
                ));
                runs.push(MaskedRun::atomic_mapped(
                    format!("\u{f02e9} {label}"),
                    Style::default()
                        .fg(theme::MOCHA_MAUVE)
                        .bg(chip_bg)
                        .add_modifier(Modifier::ITALIC),
                    true,
                    atom_pos,
                ));
                runs.push(MaskedRun::atomic_mapped(
                    PILL_RIGHT, cap_style, false, atom_pos,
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
    editor_para_idx: Option<usize>,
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
    if p.is_empty() && editor_para_idx.is_none() {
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

    let is_effectively_empty = if editor_para_idx.is_some() {
        // In Edit Mode, preserve spaces-only paragraphs so typing leading spaces moves the cursor!
        p.plain_text(show_suggestions).is_empty()
    } else {
        p.is_empty()
    };
    if is_effectively_empty {
        if let Some(ep_idx) = editor_para_idx {
            let p_chars = prefix_str.chars().count();
            let spans = if prefix_str.is_empty() {
                Vec::new()
            } else {
                vec![Span::styled(prefix_str.clone(), prefix_style)]
            };
            out.push(RenderedLine {
                line: Line::from(spans),
                plain_text: prefix_str,
                selectable_char_mask: vec![false; p_chars],
                block_idx,
                source_para_id: para_id,
                heading_crumb: crumb.to_string(),
                heading_stack: stack_titles.to_vec(),
                is_heading: p.heading_level.is_some(),
                heading_level: p.heading_level,
                image_object_id: None,
                image_row_idx: None,
                image_slot_cols: None,
                image_slot_rows: None,
                editor_pos_map: vec![None; p_chars],
                empty_editor_slots: vec![(p_chars, ep_idx)],
            });
            return;
        }
    }

    let mut runs =
        paragraph_inline_runs(p, base_style, show_suggestions, editor_para_idx, hyperlinks);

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
        .map(|(_, plain, _, _)| plain.width())
        .unwrap_or(0);

    for (idx, (spans, plain, mask, epos)) in wrapped.into_iter().enumerate() {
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
            editor_pos_map: epos,
            empty_editor_slots: Vec::new(),
        });
    }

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
            editor_pos_map: Vec::new(),
            empty_editor_slots: Vec::new(),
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
            editor_pos_map: Vec::new(),
            empty_editor_slots: Vec::new(),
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

type CellLineTuple = (
    Vec<Span<'static>>,
    String,
    Vec<bool>,
    Vec<Option<(usize, usize)>>,
    Option<usize>,
);

#[derive(Debug, Clone)]
struct RenderedCellLines {
    lines: Vec<CellLineTuple>,
    span_w: usize,
    para_id: usize,
}

#[allow(clippy::too_many_arguments)]
fn render_table(
    rows: &[Vec<TableCellAst>],
    col_count: usize,
    stable_id: i64,
    block_idx: usize,
    next_para_id: &mut usize,
    crumb: &str,
    stack_titles: &[String],
    wrap_width: usize,
    comment_badges: &[usize],
    show_suggestions: bool,
    opts: &RenderDocOptions,
    hyperlinks: &mut HyperlinkRegistry,
    out: &mut Vec<RenderedLine>,
) -> Vec<usize> {
    let row_count = rows.len();
    if row_count == 0 || col_count == 0 {
        return Vec::new();
    }

    // 1. Build full (row_span, col_span) occupancy grid!
    let mut occ: Vec<Vec<Option<CellOrigin>>> = vec![vec![None; col_count]; row_count];
    let mut cell_asts: Vec<&TableCellAst> = Vec::new();
    let mut cell_origins: Vec<CellOrigin> = Vec::new();

    for (r, row) in rows.iter().enumerate() {
        // Real Google Docs API v1 tables pad every `tableRow` to `col_count` cells with empty
        // placeholder `tableCells` at covered `(rowSpan/columnSpan)` positions! Index directly by
        // column when `row.len() == col_count` so placeholder cells never push trailing cells off!
        if row.len() == col_count {
            for (c, cell) in row.iter().enumerate() {
                if occ[r][c].is_some() {
                    continue;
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
            }
        } else {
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
    }

    // 2. Compute balanced column widths inside `wrap_width` (respecting locked widths in Edit Mode!)
    let border_overhead = col_count + 1 + col_count * 2;
    let avail = wrap_width
        .saturating_sub(border_overhead)
        .max(col_count * 4);
    let mut col_widths = if let Some(locked) = opts
        .locked_table_col_widths
        .get(&stable_id)
        .filter(|w| w.len() == col_count)
    {
        locked.clone()
    } else {
        let mut cw = vec![4usize; col_count];
        for (idx, origin) in cell_origins.iter().enumerate() {
            if origin.col_span == 1 {
                let max_line_w = cell_asts[idx]
                    .plain_text(show_suggestions)
                    .lines()
                    .map(UnicodeWidthStr::width)
                    .max()
                    .unwrap_or(0);
                cw[origin.orig_c] = cw[origin.orig_c].max(max_line_w.clamp(4, 38));
            }
        }
        cw
    };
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

        let mut cell_lines = Vec::new();
        for (cp_i, p) in cell.paragraphs.iter().enumerate() {
            let ep_idx = opts
                .editor_para_map
                .get(&format!(
                    "t:{block_idx}:{}:{}:{cp_i}",
                    origin.orig_r, origin.orig_c
                ))
                .copied();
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
            let runs = paragraph_inline_runs(p, base_style, show_suggestions, ep_idx, hyperlinks);
            if runs.is_empty() && prefix.is_empty() {
                if let Some(pi) = ep_idx {
                    cell_lines.push((Vec::new(), String::new(), Vec::new(), Vec::new(), Some(pi)));
                }
                continue;
            }
            let wrapped =
                wrap_masked_runs(&runs, &prefix, prefix_style, cont_indent, span_w.max(2));
            for (sp, pl, mk, ep) in wrapped {
                cell_lines.push((sp, pl, mk, ep, None));
            }
        }
        if cell_lines.is_empty() {
            let fallback_ep = opts
                .editor_para_map
                .get(&format!(
                    "t:{block_idx}:{}:{}:0",
                    origin.orig_r, origin.orig_c
                ))
                .copied();
            cell_lines.push((
                Vec::new(),
                String::new(),
                Vec::new(),
                Vec::new(),
                fallback_ep,
            ));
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
            let mut epos: Vec<Option<(usize, usize)>> = Vec::new();
            let mut empty_slots: Vec<(usize, usize)> = Vec::new();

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
                epos.push(None);

                if c == col_count {
                    break;
                }

                if has_h_edge(hr, c) {
                    let seg = "─".repeat(col_widths[c] + 2);
                    let cnt = seg.chars().count();
                    spans.push(Span::styled(seg.clone(), theme::border_style()));
                    plain.push_str(&seg);
                    mask.extend(std::iter::repeat_n(false, cnt));
                    epos.extend(std::iter::repeat_n(None, cnt));
                    c += 1;
                } else if let Some(origin) = occ[hr][c] {
                    let rc = &rendered_cells[origin.id];
                    let li = cell_line_cursor[origin.id];
                    cell_line_cursor[origin.id] += 1;
                    push_cell_slice(
                        &mut spans,
                        &mut plain,
                        &mut mask,
                        &mut epos,
                        &mut empty_slots,
                        rc,
                        li,
                    );
                    c = origin.orig_c + origin.col_span;
                } else {
                    let seg = " ".repeat(col_widths[c] + 2);
                    let cnt = seg.chars().count();
                    spans.push(Span::raw(seg.clone()));
                    plain.push_str(&seg);
                    mask.extend(std::iter::repeat_n(false, cnt));
                    epos.extend(std::iter::repeat_n(None, cnt));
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
                editor_pos_map: epos,
                empty_editor_slots: empty_slots,
            });
        };

    emit_border_row(0, &mut cell_line_cursor, out);

    for r in 0..row_count {
        let rh = row_heights[r];
        for line_i in 0..rh {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut plain = String::new();
            let mut mask: Vec<bool> = Vec::new();
            let mut epos: Vec<Option<(usize, usize)>> = Vec::new();
            let mut empty_slots: Vec<(usize, usize)> = Vec::new();
            let mut row_para_id = 0usize;

            let mut c = 0usize;
            while c < col_count {
                spans.push(Span::styled("│", theme::border_style()));
                plain.push('│');
                mask.push(false);
                epos.push(None);

                if let Some(origin) = occ[r][c] {
                    let rc = &rendered_cells[origin.id];
                    if row_para_id == 0 {
                        row_para_id = rc.para_id;
                    }
                    let li = cell_line_cursor[origin.id];
                    cell_line_cursor[origin.id] += 1;
                    push_cell_slice(
                        &mut spans,
                        &mut plain,
                        &mut mask,
                        &mut epos,
                        &mut empty_slots,
                        rc,
                        li,
                    );
                    c = origin.orig_c + origin.col_span;
                } else {
                    let pad = " ".repeat(col_widths[c] + 2);
                    let cnt = pad.chars().count();
                    spans.push(Span::raw(pad.clone()));
                    plain.push_str(&pad);
                    mask.extend(std::iter::repeat_n(false, cnt));
                    epos.extend(std::iter::repeat_n(None, cnt));
                    c += 1;
                }
            }
            spans.push(Span::styled("│", theme::border_style()));
            plain.push('│');
            mask.push(false);
            epos.push(None);

            if r == 0 && line_i == 0 {
                for &num in comment_badges {
                    let btxt = format!(" [\u{f0e5} #{num}]");
                    let cnt = btxt.chars().count();
                    spans.push(Span::styled(
                        btxt.clone(),
                        Style::default()
                            .fg(theme::MOCHA_YELLOW)
                            .add_modifier(Modifier::BOLD),
                    ));
                    plain.push_str(&btxt);
                    mask.extend(std::iter::repeat_n(false, cnt));
                    epos.extend(std::iter::repeat_n(None, cnt));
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
                editor_pos_map: epos,
                empty_editor_slots: empty_slots,
            });
        }

        emit_border_row(r + 1, &mut cell_line_cursor, out);
    }

    push_blank(out, block_idx, crumb, stack_titles);
    col_widths
}

fn push_cell_slice(
    spans: &mut Vec<Span<'static>>,
    plain: &mut String,
    mask: &mut Vec<bool>,
    epos: &mut Vec<Option<(usize, usize)>>,
    empty_slots: &mut Vec<(usize, usize)>,
    rc: &RenderedCellLines,
    line_idx: usize,
) {
    spans.push(Span::raw(" "));
    plain.push(' ');
    mask.push(false);
    epos.push(None);

    let cell_start_col = mask.len();
    let used_w = if let Some((c_spans, c_plain, c_mask, c_epos, empty_ep)) = rc.lines.get(line_idx)
    {
        for sp in c_spans {
            spans.push(sp.clone());
        }
        plain.push_str(c_plain);
        mask.extend(c_mask.iter().copied());
        epos.extend(c_epos.iter().copied());
        if let Some(pi) = empty_ep {
            empty_slots.push((cell_start_col, *pi));
        }
        c_plain.width()
    } else {
        0
    };

    let pad = rc.span_w.saturating_sub(used_w) + 1;
    let pad_str = " ".repeat(pad);
    spans.push(Span::raw(pad_str.clone()));
    plain.push_str(&pad_str);
    mask.extend(std::iter::repeat_n(false, pad));
    epos.extend(std::iter::repeat_n(None, pad));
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
            editor_pos_map: Vec::new(),
            empty_editor_slots: Vec::new(),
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
            editor_pos_map: Vec::new(),
            empty_editor_slots: Vec::new(),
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
        editor_pos_map: Vec::new(),
        empty_editor_slots: Vec::new(),
    });
}

fn wrap_masked_runs(
    runs: &[MaskedRun],
    first_prefix: &str,
    prefix_style: Style,
    cont_indent: usize,
    width: usize,
) -> Vec<WrappedLineTuple> {
    let mut result: Vec<WrappedLineTuple> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_plain = String::new();
    let mut cur_mask: Vec<bool> = Vec::new();
    let mut cur_epos: Vec<Option<(usize, usize)>> = Vec::new();
    let mut cur_w = 0usize;

    if !first_prefix.is_empty() {
        let p_chars = first_prefix.chars().count();
        cur_spans.push(Span::styled(first_prefix.to_string(), prefix_style));
        cur_plain.push_str(first_prefix);
        cur_mask.extend(std::iter::repeat_n(false, p_chars));
        cur_epos.extend(std::iter::repeat_n(None, p_chars));
        cur_w = first_prefix.width();
    }

    let eff_indent = cont_indent.min(width / 3);
    let indent_str = " ".repeat(eff_indent);

    let push_cont_indent = |spans: &mut Vec<Span<'static>>,
                            plain: &mut String,
                            mask: &mut Vec<bool>,
                            epos: &mut Vec<Option<(usize, usize)>>,
                            w: &mut usize| {
        *w = indent_str.len();
        if !indent_str.is_empty() {
            spans.push(Span::raw(indent_str.clone()));
            plain.push_str(&indent_str);
            mask.extend(std::iter::repeat_n(false, indent_str.len()));
            epos.extend(std::iter::repeat_n(None, indent_str.len()));
        }
    };

    for run in runs {
        let mut run_char_idx = 0usize;
        for raw_segment in run
            .text
            .split_inclusive(|c: char| c.is_whitespace() || c == '\n')
        {
            let raw_chars = raw_segment.chars().count();
            if raw_segment == "\n" {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                    std::mem::take(&mut cur_mask),
                    std::mem::take(&mut cur_epos),
                ));
                push_cont_indent(
                    &mut cur_spans,
                    &mut cur_plain,
                    &mut cur_mask,
                    &mut cur_epos,
                    &mut cur_w,
                );
                run_char_idx += raw_chars;
                continue;
            }
            let seg = raw_segment.trim_end_matches('\n');
            let seg_chars = seg.chars().count();
            let seg_epos = slice_epos(&run.editor_positions, run_char_idx, seg_chars);
            let seg_w = seg.width();
            if cur_w > eff_indent && cur_w + seg_w > width {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                    std::mem::take(&mut cur_mask),
                    std::mem::take(&mut cur_epos),
                ));
                push_cont_indent(
                    &mut cur_spans,
                    &mut cur_plain,
                    &mut cur_mask,
                    &mut cur_epos,
                    &mut cur_w,
                );
                let trimmed = seg.trim_start();
                let trim_skip = seg.chars().count().saturating_sub(trimmed.chars().count());
                if !trimmed.is_empty() {
                    let trimmed_epos = slice_epos(
                        &run.editor_positions,
                        run_char_idx + trim_skip,
                        trimmed.chars().count(),
                    );
                    push_segment_with_hard_wrap(
                        trimmed,
                        run.style,
                        run.selectable,
                        &trimmed_epos,
                        width,
                        &indent_str,
                        &mut cur_spans,
                        &mut cur_plain,
                        &mut cur_mask,
                        &mut cur_epos,
                        &mut cur_w,
                        &mut result,
                    );
                }
            } else {
                push_segment_with_hard_wrap(
                    seg,
                    run.style,
                    run.selectable,
                    &seg_epos,
                    width,
                    &indent_str,
                    &mut cur_spans,
                    &mut cur_plain,
                    &mut cur_mask,
                    &mut cur_epos,
                    &mut cur_w,
                    &mut result,
                );
            }
            if raw_segment.ends_with('\n') {
                result.push((
                    std::mem::take(&mut cur_spans),
                    std::mem::take(&mut cur_plain),
                    std::mem::take(&mut cur_mask),
                    std::mem::take(&mut cur_epos),
                ));
                push_cont_indent(
                    &mut cur_spans,
                    &mut cur_plain,
                    &mut cur_mask,
                    &mut cur_epos,
                    &mut cur_w,
                );
            }
            run_char_idx += raw_chars;
        }
    }

    if !cur_spans.is_empty() || result.is_empty() {
        result.push((cur_spans, cur_plain, cur_mask, cur_epos));
    }
    result
}

fn slice_epos(
    all: &[Option<(usize, usize)>],
    start: usize,
    len: usize,
) -> Vec<Option<(usize, usize)>> {
    if all.is_empty() {
        vec![None; len]
    } else {
        (0..len)
            .map(|i| all.get(start + i).copied().flatten())
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn push_segment_with_hard_wrap(
    seg: &str,
    style: Style,
    selectable: bool,
    seg_epos: &[Option<(usize, usize)>],
    width: usize,
    indent_str: &str,
    cur_spans: &mut Vec<Span<'static>>,
    cur_plain: &mut String,
    cur_mask: &mut Vec<bool>,
    cur_epos: &mut Vec<Option<(usize, usize)>>,
    cur_w: &mut usize,
    result: &mut Vec<WrappedLineTuple>,
) {
    let seg_w = seg.width();
    let seg_chars = seg.chars().count();
    if *cur_w + seg_w <= width || seg_w <= 1 {
        cur_spans.push(Span::styled(seg.to_string(), style));
        cur_plain.push_str(seg);
        cur_mask.extend(std::iter::repeat_n(selectable, seg_chars));
        if seg_epos.len() == seg_chars {
            cur_epos.extend_from_slice(seg_epos);
        } else {
            cur_epos.extend(std::iter::repeat_n(None, seg_chars));
        }
        *cur_w += seg_w;
        return;
    }
    let mut chunk = String::new();
    let mut chunk_epos: Vec<Option<(usize, usize)>> = Vec::new();
    for (ci, ch) in seg.chars().enumerate() {
        let cw = ch.width().unwrap_or(0);
        if *cur_w + cw > width && (!chunk.is_empty() || !cur_spans.is_empty()) {
            if !chunk.is_empty() {
                let clen = chunk.chars().count();
                cur_spans.push(Span::styled(chunk.clone(), style));
                cur_plain.push_str(&chunk);
                cur_mask.extend(std::iter::repeat_n(selectable, clen));
                cur_epos.append(&mut chunk_epos);
                chunk.clear();
            }
            result.push((
                std::mem::take(cur_spans),
                std::mem::take(cur_plain),
                std::mem::take(cur_mask),
                std::mem::take(cur_epos),
            ));
            *cur_w = indent_str.len();
            if !indent_str.is_empty() {
                cur_spans.push(Span::raw(indent_str.to_string()));
                cur_plain.push_str(indent_str);
                cur_mask.extend(std::iter::repeat_n(false, indent_str.len()));
                cur_epos.extend(std::iter::repeat_n(None, indent_str.len()));
            }
        }
        chunk.push(ch);
        chunk_epos.push(seg_epos.get(ci).copied().flatten());
        *cur_w += cw;
    }
    if !chunk.is_empty() {
        let clen = chunk.chars().count();
        cur_spans.push(Span::styled(chunk.clone(), style));
        cur_plain.push_str(&chunk);
        cur_mask.extend(std::iter::repeat_n(selectable, clen));
        cur_epos.extend(chunk_epos);
    }
}

/// Locate the rendered `(line_idx, screen_char_col)` for a live WYSIWYG editor position
/// `(para_idx, char_col)`, cleanly handling EOL (Insert mode) and empty paragraphs/table cells!
pub fn locate_editor_cursor(
    rendered: &RenderedDoc,
    para_idx: usize,
    char_col: usize,
) -> Option<(usize, usize)> {
    let mut last_seen: Option<(usize, usize, usize)> = None;
    for (li, rl) in rendered.lines.iter().enumerate() {
        for &(sc, ep) in &rl.empty_editor_slots {
            if ep == para_idx {
                return Some((li, sc));
            }
        }
        for (sc, slot) in rl.editor_pos_map.iter().enumerate() {
            if let Some((ep, ec)) = *slot {
                if ep == para_idx {
                    if ec == char_col {
                        return Some((li, sc));
                    }
                    last_seen = Some((li, sc, ec));
                }
            }
        }
    }
    last_seen.map(|(li, sc, _)| (li, sc + 1))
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
        assert!(row0.selectable_text().contains("Merged Top Right"));
    }

    #[test]
    fn docs_v1_placeholder_padded_merged_table_preserves_trailing_cells() {
        // Real Google Docs API v1 rows ALWAYS have `col_count` cells with empty placeholder cells
        // at covered `(rowSpan / columnSpan)` positions!
        let json = r#"{
          "documentId": "t2",
          "title": "Docs v1 Padded Table",
          "body": {
            "content": [
              {
                "startIndex": 1, "endIndex": 120,
                "table": {
                  "rows": 2, "columns": 3,
                  "tableRows": [
                    {
                      "tableCells": [
                        {
                          "tableCellStyle": { "rowSpan": 1, "columnSpan": 2 },
                          "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "Span 2\n" } }] } }]
                        },
                        {
                          "tableCellStyle": { "rowSpan": 1, "columnSpan": 1 },
                          "content": []
                        },
                        {
                          "tableCellStyle": { "rowSpan": 1, "columnSpan": 1 },
                          "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "Trailing Cell\n" } }] } }]
                        }
                      ]
                    },
                    {
                      "tableCells": [
                        { "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "A\n" } }] } }] },
                        { "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "B\n" } }] } }] },
                        { "content": [{ "paragraph": { "elements": [{ "textRun": { "content": "C\n" } }] } }] }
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
        let rendered = render_doc_tab(&parsed.tabs[0], 80, &HashSet::new(), true, &mut links);
        let joined: String = rendered
            .lines
            .iter()
            .map(|l| l.plain_text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Span 2"), "got:\n{joined}");
        assert!(
            joined.contains("Trailing Cell"),
            "Trailing cell must NOT be dropped by covered placeholder cell! got:\n{joined}"
        );
    }

    #[test]
    fn suggested_insertion_advances_editor_pos_map_by_one_when_hidden_or_shown() {
        let json = r#"{
          "documentId": "sugg-pos-test",
          "title": "Sugg",
          "body": {
            "content": [
              {
                "startIndex": 1,
                "endIndex": 18,
                "paragraph": {
                  "elements": [
                    { "startIndex": 1, "endIndex": 4, "textRun": { "content": "Hi " } },
                    { "startIndex": 4, "endIndex": 12, "textRun": { "content": "PROPOSED", "suggestedInsertionIds": ["s1"] } },
                    { "startIndex": 12, "endIndex": 18, "textRun": { "content": "there\n" } }
                  ]
                }
              }
            ]
          }
        }"#;
        let doc: GoogleDocument = serde_json::from_str(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&doc);
        let tab = &parsed.tabs[0];
        let mut opts = RenderDocOptions::default();
        opts.editor_para_map.insert("b:0".to_string(), 0);

        // Both when suggestions are HIDDEN and SHOWN, "there" must map starting at editor char 4
        // ("Hi " = 0..3, "\u{FFFC}" sentinel = 3, "there" = 4..9)!
        for show_sugg in [false, true] {
            let mut links = HyperlinkRegistry::new();
            let rendered =
                render_doc_tab_with_options(tab, 80, &HashSet::new(), show_sugg, &opts, &mut links);
            let line = rendered
                .lines
                .iter()
                .find(|l| l.plain_text.contains("there"))
                .expect("rendered paragraph line");
            let t_col = line.plain_text.find("there").unwrap();
            assert_eq!(
                line.editor_pos_map.get(t_col).copied().flatten(),
                Some((0, 4)),
                "show_suggestions={show_sugg}: 't' in 'there' must map to editor char 4"
            );
            if show_sugg {
                let p_col = line.plain_text.find("PROPOSED").unwrap();
                assert_eq!(
                    line.editor_pos_map.get(p_col).copied().flatten(),
                    Some((0, 3)),
                    "visible suggested insertion run must map atomically to sentinel char 3"
                );
            }
        }
    }
}
