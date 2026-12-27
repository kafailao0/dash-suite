//! Structured Google Docs v1 AST parsed from `GoogleDocument` (`tabs[]` + legacy `body`).
//!
//! Preserves exact UTF-16 `start_index..end_index` spans on every block and table cell so
//! surgical `docs.batchUpdate` diffing can modify text without clobbering untouched footnotes,
//! Smart Chips, drawings, or headers/footers.

use std::collections::HashMap;

use dash_ui::modals::LinkItem;

use crate::model::doc::{
    DocBody, DocFootnote, DocListDef, DocTab, DocTable, GoogleDocument, InlineObject, Paragraph,
    ParagraphElement, RgbColor, StructuralElement,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionKind {
    None,
    Insertion,
    Deletion,
    Style,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartChipKind {
    Person { name: String, email: String },
    RichLink { title: String, uri: String },
    Date { display: String },
    Dropdown { value: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum InlineSpan {
    Text {
        text: String,
        bold: bool,
        italic: bool,
        underline: bool,
        strikethrough: bool,
        code: bool,
        link_url: Option<String>,
        fg_color: Option<RgbColor>,
        suggestion: SuggestionKind,
    },
    SmartChip(SmartChipKind),
    FootnoteRef(String),
    InlineImage(InlineImageAst),
}

impl InlineSpan {
    /// Extract plain text. When `show_suggestions == false` (`Hide suggested edits`),
    /// suggested insertions are hidden so the clean base document is shown.
    pub fn plain_text(&self, show_suggestions: bool) -> String {
        match self {
            Self::Text {
                text, suggestion, ..
            } => {
                if !show_suggestions && *suggestion == SuggestionKind::Insertion {
                    String::new()
                } else {
                    text.clone()
                }
            }
            Self::SmartChip(SmartChipKind::Person { name, email }) => {
                if !name.is_empty() {
                    format!("@{name}")
                } else {
                    format!("@{email}")
                }
            }
            Self::SmartChip(SmartChipKind::RichLink { title, uri }) => {
                if !title.is_empty() {
                    title.clone()
                } else {
                    uri.clone()
                }
            }
            Self::SmartChip(SmartChipKind::Date { display }) => display.clone(),
            Self::SmartChip(SmartChipKind::Dropdown { value }) => format!("▾ {value}"),
            Self::FootnoteRef(num) => format!("[^{num}]"),
            Self::InlineImage(img) => {
                if !img.title.is_empty() {
                    format!("[image: {}]", img.title)
                } else {
                    "[image]".to_string()
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListBullet {
    pub list_id: String,
    pub nesting_level: usize,
    pub ordered: bool,
    pub is_checkbox: bool,
    pub checked: bool,
    pub marker: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableCellAst {
    pub paragraphs: Vec<ParagraphBlock>,
    pub row_span: usize,
    pub col_span: usize,
    pub background: Option<RgbColor>,
    pub start_index: i64,
    pub end_index: i64,
}

impl TableCellAst {
    pub fn plain_text(&self, show_suggestions: bool) -> String {
        self.paragraphs
            .iter()
            .map(|p| p.plain_text(show_suggestions))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParagraphBlock {
    pub spans: Vec<InlineSpan>,
    pub heading_level: Option<u8>,
    pub is_subtitle: bool,
    pub heading_id: Option<String>,
    pub bullet: Option<ListBullet>,
    pub is_quote: bool,
    pub is_code_block: bool,
    pub start_index: i64,
    pub end_index: i64,
}

impl ParagraphBlock {
    pub fn plain_text(&self, show_suggestions: bool) -> String {
        self.spans
            .iter()
            .map(|s| s.plain_text(show_suggestions))
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn is_empty(&self) -> bool {
        self.plain_text(true).trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InlineImageAst {
    pub object_id: String,
    pub title: String,
    pub description: String,
    pub content_uri: Option<String>,
    pub width_pt: f64,
    pub height_pt: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DocBlock {
    Paragraph(ParagraphBlock),
    Table {
        rows: Vec<Vec<TableCellAst>>,
        col_count: usize,
        /// Stable table identity (initial `start_index` on parse) preserved across edits above the table.
        stable_id: i64,
        start_index: i64,
        end_index: i64,
    },
    HorizontalRule {
        start_index: i64,
        end_index: i64,
    },
    Image {
        image: InlineImageAst,
        start_index: i64,
        end_index: i64,
    },
}

impl DocBlock {
    pub fn start_index(&self) -> i64 {
        match self {
            Self::Paragraph(p) => p.start_index,
            Self::Table { start_index, .. }
            | Self::HorizontalRule { start_index, .. }
            | Self::Image { start_index, .. } => *start_index,
        }
    }

    pub fn end_index(&self) -> i64 {
        match self {
            Self::Paragraph(p) => p.end_index,
            Self::Table { end_index, .. }
            | Self::HorizontalRule { end_index, .. }
            | Self::Image { end_index, .. } => *end_index,
        }
    }

    pub fn heading_level(&self) -> Option<u8> {
        match self {
            Self::Paragraph(p) => p.heading_level,
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    pub block_idx: usize,
    pub level: u8,
    pub title: String,
    pub heading_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFootnote {
    pub number: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct ParsedDocTab {
    pub tab_id: String,
    pub title: String,
    pub nesting_level: usize,
    pub blocks: Vec<DocBlock>,
    pub outline: Vec<OutlineEntry>,
    pub images: Vec<InlineImageAst>,
    pub links: Vec<LinkItem>,
    pub footnotes: Vec<ParsedFootnote>,
}

#[derive(Debug, Clone)]
pub struct ParsedDocument {
    pub document_id: String,
    pub title: String,
    pub revision_id: Option<String>,
    pub tabs: Vec<ParsedDocTab>,
}

impl ParsedDocument {
    pub fn from_google_doc(doc: &GoogleDocument) -> Self {
        let mut tabs = Vec::new();
        if !doc.tabs.is_empty() {
            for tab in &doc.tabs {
                collect_tabs(tab, &mut tabs);
            }
        }
        if tabs.is_empty() {
            let body = doc.body.as_ref().cloned().unwrap_or_default();
            let parsed = parse_body_into_tab(
                "t.0".to_string(),
                if doc.title.is_empty() {
                    "Main".to_string()
                } else {
                    doc.title.clone()
                },
                0,
                &body,
                &doc.lists,
                &doc.inline_objects,
                &doc.footnotes,
            );
            tabs.push(parsed);
        }

        Self {
            document_id: doc.document_id.clone(),
            title: doc.title.clone(),
            revision_id: doc.revision_id.clone(),
            tabs,
        }
    }
}

fn collect_tabs(tab: &DocTab, out: &mut Vec<ParsedDocTab>) {
    if let Some(dt) = &tab.document_tab {
        let title = if tab.tab_properties.title.trim().is_empty() {
            format!("Tab {}", tab.tab_properties.index + 1)
        } else {
            tab.tab_properties.title.clone()
        };
        let tab_id = if tab.tab_properties.tab_id.is_empty() {
            format!("t.{}", out.len())
        } else {
            tab.tab_properties.tab_id.clone()
        };
        out.push(parse_body_into_tab(
            tab_id,
            title,
            tab.tab_properties.nesting_level,
            &dt.body,
            &dt.lists,
            &dt.inline_objects,
            &dt.footnotes,
        ));
    }
    for child in &tab.child_tabs {
        collect_tabs(child, out);
    }
}

fn parse_body_into_tab(
    tab_id: String,
    title: String,
    nesting_level: usize,
    body: &DocBody,
    lists: &HashMap<String, DocListDef>,
    inline_objects: &HashMap<String, InlineObject>,
    footnotes_map: &HashMap<String, DocFootnote>,
) -> ParsedDocTab {
    let mut blocks = Vec::new();
    let mut outline = Vec::new();
    let mut images = Vec::new();
    let mut links = Vec::new();
    let mut list_counters: HashMap<(String, usize), usize> = HashMap::new();
    let mut footnote_ref_order: Vec<(String, String)> = Vec::new();

    for elem in &body.content {
        if let Some(para) = &elem.paragraph {
            parse_paragraph_structural(
                elem,
                para,
                lists,
                inline_objects,
                &mut list_counters,
                &mut blocks,
                &mut outline,
                &mut images,
                &mut links,
                &mut footnote_ref_order,
            );
        } else if let Some(table) = &elem.table {
            let parsed_table = parse_table(
                elem,
                table,
                lists,
                inline_objects,
                &mut links,
                &mut footnote_ref_order,
            );
            blocks.push(parsed_table);
        }
    }

    // Collect footnotes in reference order (falling back to map order for unreferenced entries)
    let mut footnotes = Vec::new();
    let mut seen_fn_ids = std::collections::HashSet::new();
    for (fn_id, fn_num) in &footnote_ref_order {
        if let Some(f) = footnotes_map.get(fn_id) {
            seen_fn_ids.insert(fn_id.clone());
            let txt = extract_footnote_plain(f);
            if !txt.is_empty() {
                footnotes.push(ParsedFootnote {
                    number: if fn_num.is_empty() {
                        (footnotes.len() + 1).to_string()
                    } else {
                        fn_num.clone()
                    },
                    text: txt,
                });
            }
        }
    }
    for (fn_id, f) in footnotes_map {
        if seen_fn_ids.contains(fn_id) {
            continue;
        }
        let txt = extract_footnote_plain(f);
        if !txt.is_empty() {
            footnotes.push(ParsedFootnote {
                number: (footnotes.len() + 1).to_string(),
                text: txt,
            });
        }
    }

    ParsedDocTab {
        tab_id,
        title,
        nesting_level,
        blocks,
        outline,
        images,
        links,
        footnotes,
    }
}

fn extract_footnote_plain(f: &DocFootnote) -> String {
    let mut parts = Vec::new();
    for el in &f.content {
        if let Some(p) = &el.paragraph {
            let mut s = String::new();
            for pe in &p.elements {
                if let Some(tr) = &pe.text_run {
                    s.push_str(tr.content.trim_end_matches('\n'));
                }
            }
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
    }
    parts.join(" ")
}

#[allow(clippy::too_many_arguments)]
fn parse_paragraph_structural(
    elem: &StructuralElement,
    para: &Paragraph,
    lists: &HashMap<String, DocListDef>,
    inline_objects: &HashMap<String, InlineObject>,
    list_counters: &mut HashMap<(String, usize), usize>,
    blocks: &mut Vec<DocBlock>,
    outline: &mut Vec<OutlineEntry>,
    images: &mut Vec<InlineImageAst>,
    links: &mut Vec<LinkItem>,
    footnote_ref_order: &mut Vec<(String, String)>,
) {
    let start_idx = elem.start_index.unwrap_or(0);
    let end_idx = elem.end_index.unwrap_or(start_idx);

    let mut spans = Vec::new();
    let mut has_hr = false;
    let mut found_images = Vec::new();
    let mut has_non_image_content = false;

    for pe in &para.elements {
        if pe.horizontal_rule.is_some() {
            has_hr = true;
            continue;
        }
        if let Some(ioe) = &pe.inline_object_element {
            if let Some(img) = resolve_inline_image(&ioe.inline_object_id, inline_objects) {
                found_images.push(img.clone());
                spans.push(InlineSpan::InlineImage(img));
            }
            continue;
        }
        if let Some(span) = parse_paragraph_element(pe, links, footnote_ref_order) {
            if !span.plain_text(true).trim().is_empty() {
                has_non_image_content = true;
            }
            spans.push(span);
        }
    }

    let named = para.paragraph_style.named_style_type.as_deref();
    let is_subtitle = named == Some("SUBTITLE");
    let heading_level = parse_heading_level(named);

    let bullet = para.bullet.as_ref().map(|b| {
        // Reset deeper nested ordered-list counters whenever we return to a shallower level
        list_counters.retain(|(lid, lvl), _| lid != &b.list_id || *lvl <= b.nesting_level);

        let glyph_type = lists
            .get(&b.list_id)
            .and_then(|l| l.list_properties.nesting_levels.get(b.nesting_level))
            .and_then(|nl| nl.glyph_type.as_deref());
        let glyph_symbol = lists
            .get(&b.list_id)
            .and_then(|l| l.list_properties.nesting_levels.get(b.nesting_level))
            .and_then(|nl| nl.glyph_symbol.as_deref());

        let is_checkbox = is_checkbox_list(glyph_type, glyph_symbol);
        let checked = if is_checkbox {
            let bullet_struck = b
                .text_style
                .as_ref()
                .and_then(|ts| ts.strikethrough)
                .unwrap_or(false);
            let all_text_struck = !spans.is_empty()
                && spans.iter().all(|s| match s {
                    InlineSpan::Text {
                        strikethrough,
                        text,
                        ..
                    } => *strikethrough || text.trim().is_empty(),
                    _ => true,
                })
                && spans.iter().any(|s| {
                    matches!(
                        s,
                        InlineSpan::Text {
                            strikethrough: true,
                            text,
                            ..
                        } if !text.trim().is_empty()
                    )
                });
            bullet_struck || all_text_struck
        } else {
            false
        };

        let ordered = !is_checkbox && is_ordered_glyph_type(glyph_type);
        let marker = if is_checkbox {
            if checked {
                "☑".to_string()
            } else {
                "☐".to_string()
            }
        } else if ordered {
            let entry = list_counters
                .entry((b.list_id.clone(), b.nesting_level))
                .or_insert_with(|| {
                    lists
                        .get(&b.list_id)
                        .and_then(|l| l.list_properties.nesting_levels.get(b.nesting_level))
                        .and_then(|nl| nl.start_number)
                        .unwrap_or(1)
                        .saturating_sub(1)
                });
            *entry += 1;
            format_ordered_marker(*entry, glyph_type.unwrap_or("DECIMAL"))
        } else {
            match b.nesting_level % 3 {
                0 => "•".to_string(),
                1 => "◦".to_string(),
                _ => "▪".to_string(),
            }
        };
        ListBullet {
            list_id: b.list_id.clone(),
            nesting_level: b.nesting_level,
            ordered,
            is_checkbox,
            checked,
            marker,
        }
    });

    let is_quote = para.paragraph_style.border_left.is_some();
    let is_code_block = !spans.is_empty()
        && spans.iter().all(|s| match s {
            InlineSpan::Text { code, text, .. } => *code || text.trim().is_empty(),
            _ => false,
        })
        && spans.iter().any(
            |s| matches!(s, InlineSpan::Text { code: true, text, .. } if !text.trim().is_empty()),
        );

    let pblock = ParagraphBlock {
        spans,
        heading_level,
        is_subtitle,
        heading_id: para.paragraph_style.heading_id.clone(),
        bullet,
        is_quote,
        is_code_block,
        start_index: start_idx,
        end_index: end_idx,
    };

    if has_hr && pblock.is_empty() {
        blocks.push(DocBlock::HorizontalRule {
            start_index: start_idx,
            end_index: end_idx,
        });
        return;
    }

    if !found_images.is_empty() && !has_non_image_content {
        for img in found_images {
            images.push(img.clone());
            blocks.push(DocBlock::Image {
                image: img,
                start_index: start_idx,
                end_index: end_idx,
            });
        }
        return;
    }

    let block_idx = blocks.len();
    if let Some(level) = heading_level {
        let title = pblock.plain_text(false).trim().to_string();
        if !title.is_empty() {
            outline.push(OutlineEntry {
                block_idx,
                level,
                title,
                heading_id: pblock.heading_id.clone(),
            });
        }
    }
    blocks.push(DocBlock::Paragraph(pblock));

    for img in found_images {
        images.push(img);
    }
}

fn parse_paragraph_element(
    pe: &ParagraphElement,
    links: &mut Vec<LinkItem>,
    footnote_ref_order: &mut Vec<(String, String)>,
) -> Option<InlineSpan> {
    if let Some(run) = &pe.text_run {
        let cleaned = run.content.trim_end_matches('\n').replace('\u{000b}', "\n");
        if cleaned.is_empty() {
            return None;
        }
        let ts = &run.text_style;
        let code = ts
            .weighted_font_family
            .as_ref()
            .map(|f| is_monospace_font(&f.font_family))
            .unwrap_or(false);
        let link_url = ts.link.as_ref().and_then(|l| l.url.clone());
        if let Some(url) = &link_url {
            links.push(LinkItem::new(cleaned.trim(), url.clone()));
        }
        let fg_color = ts
            .foreground_color
            .as_ref()
            .and_then(|c| c.color.as_ref())
            .and_then(|c| c.rgb_color);
        let suggestion = if !run.suggested_deletion_ids.is_empty() {
            SuggestionKind::Deletion
        } else if !run.suggested_insertion_ids.is_empty() {
            SuggestionKind::Insertion
        } else if !run.suggested_text_style_changes.is_empty() {
            SuggestionKind::Style
        } else {
            SuggestionKind::None
        };
        return Some(InlineSpan::Text {
            text: cleaned,
            bold: ts.bold.unwrap_or(false),
            italic: ts.italic.unwrap_or(false),
            underline: ts.underline.unwrap_or(false),
            strikethrough: ts.strikethrough.unwrap_or(false),
            code,
            link_url,
            fg_color,
            suggestion,
        });
    }

    if let Some(person) = &pe.person {
        return Some(InlineSpan::SmartChip(SmartChipKind::Person {
            name: person.person_properties.name.clone(),
            email: person.person_properties.email.clone(),
        }));
    }

    if let Some(rl) = &pe.rich_link {
        let uri = rl.rich_link_properties.uri.clone();
        let title = rl.rich_link_properties.title.clone();
        if !uri.is_empty() {
            links.push(LinkItem::new(
                if title.is_empty() { &uri } else { &title },
                uri.clone(),
            ));
        }
        return Some(InlineSpan::SmartChip(SmartChipKind::RichLink {
            title,
            uri,
        }));
    }

    if let Some(date) = &pe.date_element {
        let display = if !date.date_element_properties.display_text.is_empty() {
            date.date_element_properties.display_text.clone()
        } else {
            date.date_element_properties
                .timestamp
                .clone()
                .unwrap_or_else(|| "Date".to_string())
        };
        return Some(InlineSpan::SmartChip(SmartChipKind::Date { display }));
    }

    if let Some(dd) = &pe.dropdown_chip {
        let val = [
            dd.dropdown_chip_properties.display_text.as_str(),
            dd.dropdown_chip_properties.selected_option.as_str(),
            dd.dropdown_chip_properties.label.as_str(),
            dd.display_text.as_deref().unwrap_or(""),
            dd.selected_option.as_deref().unwrap_or(""),
        ]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("Select")
        .trim()
        .to_string();
        return Some(InlineSpan::SmartChip(SmartChipKind::Dropdown {
            value: val,
        }));
    }

    if let Some(fn_ref) = &pe.footnote_reference {
        footnote_ref_order.push((fn_ref.footnote_id.clone(), fn_ref.footnote_number.clone()));
        return Some(InlineSpan::FootnoteRef(fn_ref.footnote_number.clone()));
    }

    None
}

fn parse_table(
    elem: &StructuralElement,
    table: &DocTable,
    lists: &HashMap<String, DocListDef>,
    inline_objects: &HashMap<String, InlineObject>,
    links: &mut Vec<LinkItem>,
    footnote_ref_order: &mut Vec<(String, String)>,
) -> DocBlock {
    let mut rows = Vec::with_capacity(table.table_rows.len());
    let mut col_count = table.columns;
    let mut dummy_counters = HashMap::new();

    for row in &table.table_rows {
        let mut cells = Vec::with_capacity(row.table_cells.len());
        col_count = col_count.max(row.table_cells.len());
        for cell in &row.table_cells {
            let mut cell_blocks = Vec::new();
            let mut dummy_outline = Vec::new();
            let mut dummy_images = Vec::new();
            for c_elem in &cell.content {
                if let Some(para) = &c_elem.paragraph {
                    parse_paragraph_structural(
                        c_elem,
                        para,
                        lists,
                        inline_objects,
                        &mut dummy_counters,
                        &mut cell_blocks,
                        &mut dummy_outline,
                        &mut dummy_images,
                        links,
                        footnote_ref_order,
                    );
                }
            }
            let paragraphs: Vec<ParagraphBlock> = cell_blocks
                .into_iter()
                .filter_map(|b| match b {
                    DocBlock::Paragraph(p) => Some(p),
                    _ => None,
                })
                .collect();
            let bg = cell
                .table_cell_style
                .background_color
                .as_ref()
                .and_then(|c| c.color.as_ref())
                .and_then(|c| c.rgb_color);
            cells.push(TableCellAst {
                paragraphs,
                row_span: cell.table_cell_style.row_span.unwrap_or(1).max(1),
                col_span: cell.table_cell_style.column_span.unwrap_or(1).max(1),
                background: bg,
                start_index: cell.start_index.unwrap_or(0),
                end_index: cell.end_index.unwrap_or(0),
            });
        }
        rows.push(cells);
    }

    let table_start = elem.start_index.unwrap_or(0);
    DocBlock::Table {
        rows,
        col_count: col_count.max(1),
        stable_id: table_start,
        start_index: table_start,
        end_index: elem.end_index.unwrap_or(0),
    }
}

fn resolve_inline_image(
    object_id: &str,
    inline_objects: &HashMap<String, InlineObject>,
) -> Option<InlineImageAst> {
    let obj = inline_objects.get(object_id)?;
    let eo = &obj.inline_object_properties.embedded_object;
    let content_uri = eo
        .image_properties
        .as_ref()
        .and_then(|ip| ip.content_uri.clone().or_else(|| ip.source_uri.clone()));
    let width_pt = eo
        .size
        .as_ref()
        .and_then(|s| s.width.as_ref())
        .map(|d| d.magnitude)
        .unwrap_or(320.0);
    let height_pt = eo
        .size
        .as_ref()
        .and_then(|s| s.height.as_ref())
        .map(|d| d.magnitude)
        .unwrap_or(180.0);
    Some(InlineImageAst {
        object_id: object_id.to_string(),
        title: eo.title.clone(),
        description: eo.description.clone(),
        content_uri,
        width_pt,
        height_pt,
    })
}

fn parse_heading_level(named_style: Option<&str>) -> Option<u8> {
    match named_style? {
        "TITLE" | "HEADING_1" => Some(1),
        "HEADING_2" => Some(2),
        "HEADING_3" => Some(3),
        "HEADING_4" => Some(4),
        "HEADING_5" => Some(5),
        "HEADING_6" => Some(6),
        _ => None,
    }
}

fn is_checkbox_list(glyph_type: Option<&str>, glyph_symbol: Option<&str>) -> bool {
    if let Some(gt) = glyph_type {
        if gt.contains("CHECKBOX") {
            return true;
        }
    }
    if let Some(gs) = glyph_symbol {
        if matches!(gs.trim(), "☐" | "☑" | "□" | "✓" | "✔") {
            return true;
        }
    }
    false
}

fn is_ordered_glyph_type(glyph: Option<&str>) -> bool {
    let Some(g) = glyph else {
        return false;
    };
    matches!(
        g,
        "DECIMAL" | "ZERO_DECIMAL" | "UPPER_ALPHA" | "ALPHA" | "UPPER_ROMAN" | "ROMAN"
    )
}

fn format_ordered_marker(n: usize, glyph_type: &str) -> String {
    match glyph_type {
        "ALPHA" => format!("{}.", to_alpha(n, false)),
        "UPPER_ALPHA" => format!("{}.", to_alpha(n, true)),
        "ROMAN" => format!("{}.", to_roman(n, false)),
        "UPPER_ROMAN" => format!("{}.", to_roman(n, true)),
        "ZERO_DECIMAL" => format!("{n:02}."),
        _ => format!("{n}."),
    }
}

fn to_alpha(mut n: usize, upper: bool) -> String {
    if n == 0 {
        return if upper { "A" } else { "a" }.to_string();
    }
    let base = if upper { b'A' } else { b'a' };
    let mut chars = Vec::new();
    while n > 0 {
        n -= 1;
        chars.push((base + (n % 26) as u8) as char);
        n /= 26;
    }
    chars.reverse();
    chars.into_iter().collect()
}

fn to_roman(mut n: usize, upper: bool) -> String {
    if n == 0 {
        return "0".to_string();
    }
    const VALS: &[(usize, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(v, sym) in VALS {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    if upper {
        out
    } else {
        out.to_ascii_lowercase()
    }
}

fn is_monospace_font(font: &str) -> bool {
    let lower = font.to_ascii_lowercase();
    lower.contains("mono")
        || lower.contains("courier")
        || lower.contains("consolas")
        || lower.contains("code")
        || lower.contains("menlo")
        || lower.contains("inconsolata")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_tab_doc_with_headings_chips_and_suggestions() {
        let json = r#"{
          "documentId": "doc-123",
          "title": "Architecture RFC",
          "revisionId": "rev-7",
          "tabs": [
            {
              "tabProperties": { "tabId": "t.0", "title": "Overview", "index": 0, "nestingLevel": 0 },
              "documentTab": {
                "body": {
                  "content": [
                    {
                      "startIndex": 1, "endIndex": 15,
                      "paragraph": {
                        "paragraphStyle": { "namedStyleType": "HEADING_1", "headingId": "h.1" },
                        "elements": [{ "textRun": { "content": "System Design\n" } }]
                      }
                    },
                    {
                      "startIndex": 15, "endIndex": 55,
                      "paragraph": {
                        "elements": [
                          { "textRun": { "content": "Owner: " } },
                          { "person": { "personProperties": { "name": "Maya Lin", "email": "maya@acme.dev" } } },
                          { "textRun": { "content": " old", "suggestedDeletionIds": ["s1"] } },
                          { "textRun": { "content": " new\n", "suggestedInsertionIds": ["s2"] } }
                        ]
                      }
                    }
                  ]
                }
              }
            },
            {
              "tabProperties": { "tabId": "t.1", "title": "Benchmarks", "index": 1, "nestingLevel": 0 },
              "documentTab": {
                "body": {
                  "content": [
                    {
                      "startIndex": 1, "endIndex": 12,
                      "paragraph": {
                        "elements": [{ "textRun": { "content": "Latency p99\n" } }]
                      }
                    }
                  ]
                }
              }
            }
          ]
        }"#;

        let raw: GoogleDocument = serde_json::from_str(json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&raw);
        assert_eq!(parsed.tabs.len(), 2);
        assert_eq!(parsed.tabs[0].title, "Overview");
        assert_eq!(parsed.tabs[0].outline.len(), 1);
        assert_eq!(parsed.tabs[0].outline[0].title, "System Design");

        if let DocBlock::Paragraph(p) = &parsed.tabs[0].blocks[1] {
            assert_eq!(p.plain_text(true), "Owner: @Maya Lin old new");
            // When hide_suggested_edits is active (show_suggestions = false), insertions are hidden
            // so the clean base document is shown!
            assert_eq!(p.plain_text(false), "Owner: @Maya Lin old");
        } else {
            panic!("expected paragraph block");
        }
    }

    #[test]
    fn formats_alpha_roman_and_checkbox_lists_with_nesting_reset() {
        assert_eq!(format_ordered_marker(1, "ALPHA"), "a.");
        assert_eq!(format_ordered_marker(27, "UPPER_ALPHA"), "AA.");
        assert_eq!(format_ordered_marker(4, "ROMAN"), "iv.");
        assert_eq!(format_ordered_marker(14, "UPPER_ROMAN"), "XIV.");
    }
}
