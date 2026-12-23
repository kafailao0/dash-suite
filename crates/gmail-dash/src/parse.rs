use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use std::collections::HashSet;
use std::sync::OnceLock;
use unicode_width::UnicodeWidthStr;

/// A hyperlink extracted from an email body (for OSC 8 rendering and link picker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedLink {
    pub label: String,
    pub url: String,
}

/// A structured inline text span with styling and optional OSC 8 URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link_url: Option<String>,
}

impl StyledSpan {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            bold: false,
            italic: false,
            code: false,
            link_url: None,
        }
    }
}

/// A genuine tabular data table extracted from HTML, suitable for Unicode box-drawing and horizontal panning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataTable {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl DataTable {
    /// Render the table into Unicode box-drawing lines (`┌─┬─┐`, `│`, `├─┼─┤`, `└─┴─┘`).
    pub fn render_box_lines(&self) -> Vec<String> {
        let num_cols = self
            .headers
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        if num_cols == 0 {
            return Vec::new();
        }

        let mut widths = vec![1usize; num_cols];
        for (i, h) in self.headers.iter().enumerate() {
            widths[i] = widths[i].max(UnicodeWidthStr::width(h.as_str()));
        }
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(UnicodeWidthStr::width(cell.as_str()));
            }
        }

        let border = |left: char, mid: char, right: char| -> String {
            let mut s = String::new();
            s.push(left);
            for (i, &w) in widths.iter().enumerate() {
                if i > 0 {
                    s.push(mid);
                }
                for _ in 0..(w + 2) {
                    s.push('─');
                }
            }
            s.push(right);
            s
        };

        let format_row = |cells: &[String]| -> String {
            let mut s = String::new();
            s.push('│');
            for (i, &w) in widths.iter().enumerate() {
                let text = cells.get(i).map(String::as_str).unwrap_or("");
                let pad = w.saturating_sub(UnicodeWidthStr::width(text));
                s.push(' ');
                s.push_str(text);
                for _ in 0..=pad {
                    s.push(' ');
                }
                s.push('│');
            }
            s
        };

        let mut lines = Vec::new();
        lines.push(border('┌', '┬', '┐'));
        if !self.headers.is_empty() {
            lines.push(format_row(&self.headers));
            lines.push(border('├', '┼', '┤'));
        }
        for row in &self.rows {
            lines.push(format_row(row));
        }
        lines.push(border('└', '┴', '┘'));
        lines
    }
}

/// Structured content block produced by the email body parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentBlock {
    Heading {
        level: u8,
        spans: Vec<StyledSpan>,
    },
    Paragraph(Vec<StyledSpan>),
    CodeBlock {
        language: Option<String>,
        content: String,
    },
    ListItem {
        ordered: bool,
        index: Option<usize>,
        depth: usize,
        spans: Vec<StyledSpan>,
    },
    Table(DataTable),
    BlockQuote(Vec<ContentBlock>),
    FoldableQuote {
        header: Option<String>,
        preview: String,
        lines: Vec<String>,
    },
    HorizontalRule,
    Image {
        alt: String,
        src: String,
    },
}

/// Result of parsing an email message body.
#[derive(Debug, Clone, Default)]
pub struct ParsedMessage {
    pub blocks: Vec<ContentBlock>,
    pub links: Vec<ExtractedLink>,
}

/// Parse an email message body, preferring `text/html` over `text/plain` when present.
///
/// If HTML parsing yields no readable content blocks (for example image-map-only emails)
/// and `text/plain` is available, falls back to `parse_plain_text` while preserving links
/// extracted from the HTML.
pub fn parse_message_body(html: Option<&str>, plain: Option<&str>) -> ParsedMessage {
    let html_trimmed = html.map(str::trim).filter(|s| !s.is_empty());
    let plain_trimmed = plain.map(str::trim).filter(|s| !s.is_empty());

    if let Some(h) = html_trimmed {
        let parsed = parse_html(h);
        if has_readable_content(&parsed.blocks) {
            return parsed;
        }
        if let Some(p) = plain_trimmed {
            let mut fallback = parse_plain_text(p);
            let mut seen: HashSet<String> = fallback.links.iter().map(|l| l.url.clone()).collect();
            for link in parsed.links {
                if seen.insert(link.url.clone()) {
                    fallback.links.push(link);
                }
            }
            return fallback;
        }
        return parsed;
    }
    if let Some(p) = plain_trimmed {
        return parse_plain_text(p);
    }
    ParsedMessage::default()
}

fn has_readable_content(blocks: &[ContentBlock]) -> bool {
    blocks
        .iter()
        .any(|b| !matches!(b, ContentBlock::HorizontalRule))
}

/// Parse an HTML email body into structured blocks, tables, foldable quotes, and extracted links.
pub fn parse_html(html: &str) -> ParsedMessage {
    let doc = Html::parse_document(html);
    let mut ctx = HtmlParseContext::default();

    let body_sel = Selector::parse("body").expect("valid body selector");
    if let Some(body) = doc.select(&body_sel).next() {
        ctx.walk_children(body, InlineStyle::default(), 0);
    } else {
        ctx.walk_children(doc.root_element(), InlineStyle::default(), 0);
    }
    ctx.flush_paragraph();

    // Post-process consecutive plain paragraphs that contain plain-text quoted replies
    let blocks = unwrap_if_quote_only(fold_inline_text_quotes(ctx.blocks));

    ParsedMessage {
        blocks,
        links: ctx.links,
    }
}

/// Parse a `text/plain` email body with URL extraction and quoted-reply folding.
pub fn parse_plain_text(text: &str) -> ParsedMessage {
    let mut links = Vec::new();
    let mut seen_urls = HashSet::new();
    extract_urls_from_text(text, &mut links, &mut seen_urls);

    let raw_lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut idx = 0;

    while idx < raw_lines.len() {
        let line = raw_lines[idx];
        let trimmed = line.trim();

        // Check for "On ..., X wrote:" followed by quoted or remaining lines
        if is_quote_attribution_line(trimmed) {
            let header = trimmed.to_string();
            idx += 1;
            let mut quoted_lines = Vec::new();
            while idx < raw_lines.len() {
                quoted_lines.push(raw_lines[idx].to_string());
                idx += 1;
            }
            let preview = build_quote_preview(Some(&header), &quoted_lines);
            blocks.push(ContentBlock::FoldableQuote {
                header: Some(header),
                preview,
                lines: quoted_lines,
            });
            break;
        }

        // Check for "-----Original Message-----" separator
        if is_original_message_separator(trimmed) {
            let header = trimmed.to_string();
            idx += 1;
            let mut quoted_lines = Vec::new();
            while idx < raw_lines.len() {
                quoted_lines.push(raw_lines[idx].to_string());
                idx += 1;
            }
            let preview = build_quote_preview(Some(&header), &quoted_lines);
            blocks.push(ContentBlock::FoldableQuote {
                header: Some(header),
                preview,
                lines: quoted_lines,
            });
            break;
        }

        // Check for contiguous `> ...` quoted block
        if trimmed.starts_with('>') {
            let mut quoted_lines = Vec::new();
            while idx < raw_lines.len() {
                let t = raw_lines[idx].trim();
                if t.starts_with('>')
                    || (t.is_empty()
                        && raw_lines
                            .get(idx + 1)
                            .is_some_and(|n| n.trim().starts_with('>')))
                {
                    quoted_lines.push(raw_lines[idx].to_string());
                    idx += 1;
                } else {
                    break;
                }
            }
            let preview = build_quote_preview(None, &quoted_lines);
            blocks.push(ContentBlock::FoldableQuote {
                header: None,
                preview,
                lines: quoted_lines,
            });
            continue;
        }

        if trimmed.is_empty() {
            idx += 1;
            continue;
        }

        // Accumulate a paragraph until blank line or quote start
        let mut para_lines = Vec::new();
        while idx < raw_lines.len() {
            let t = raw_lines[idx].trim();
            if t.is_empty()
                || t.starts_with('>')
                || is_quote_attribution_line(t)
                || is_original_message_separator(t)
            {
                break;
            }
            para_lines.push(raw_lines[idx]);
            idx += 1;
        }

        let joined = para_lines.join(" ");
        let spans = linkify_plain_text(&joined);
        if !spans.is_empty() {
            blocks.push(ContentBlock::Paragraph(spans));
        }
    }

    let blocks = unwrap_if_quote_only(blocks);

    ParsedMessage { blocks, links }
}

fn unwrap_if_quote_only(blocks: Vec<ContentBlock>) -> Vec<ContentBlock> {
    let has_non_quote = blocks.iter().any(|b| {
        !matches!(
            b,
            ContentBlock::FoldableQuote { .. } | ContentBlock::HorizontalRule
        )
    });
    if has_non_quote || blocks.is_empty() {
        return blocks;
    }

    let mut out = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::FoldableQuote { header, lines, .. } => {
                if let Some(h) = header {
                    if !h.trim().is_empty() {
                        out.push(ContentBlock::Paragraph(vec![StyledSpan {
                            text: h,
                            bold: true,
                            italic: false,
                            code: false,
                            link_url: None,
                        }]));
                    }
                }
                for line in lines {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let spans = linkify_plain_text(trimmed);
                        if !spans.is_empty() {
                            out.push(ContentBlock::Paragraph(spans));
                        }
                    }
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    code: bool,
    link_url: Option<String>,
}

#[derive(Default)]
struct HtmlParseContext {
    blocks: Vec<ContentBlock>,
    current_spans: Vec<StyledSpan>,
    links: Vec<ExtractedLink>,
    seen_urls: HashSet<String>,
}

impl HtmlParseContext {
    fn flush_paragraph(&mut self) {
        let spans = normalize_spans(std::mem::take(&mut self.current_spans));
        if !spans.is_empty() {
            self.blocks.push(ContentBlock::Paragraph(spans));
        }
    }

    fn record_link(&mut self, label: &str, url: &str) {
        let clean_url = url.trim();
        if clean_url.is_empty()
            || clean_url.starts_with("javascript:")
            || clean_url.starts_with('#')
        {
            return;
        }
        if self.seen_urls.insert(clean_url.to_string()) {
            let clean_label = collapse_whitespace(label);
            let label = if clean_label.is_empty() {
                clean_url.to_string()
            } else {
                clean_label
            };
            self.links.push(ExtractedLink {
                label,
                url: clean_url.to_string(),
            });
        }
    }

    fn push_text(&mut self, text: &str, style: &InlineStyle) {
        let collapsed = if style.code {
            text.to_string()
        } else {
            collapse_whitespace_preserving_edges(text)
        };
        if collapsed.is_empty() {
            return;
        }
        if !style.code && collapsed == " " && self.current_spans.is_empty() {
            return;
        }
        if let Some(last) = self.current_spans.last_mut() {
            if last.bold == style.bold
                && last.italic == style.italic
                && last.code == style.code
                && last.link_url == style.link_url
            {
                if !(last.text.ends_with(' ') && collapsed.starts_with(' ')) {
                    last.text.push_str(&collapsed);
                } else {
                    last.text.push_str(collapsed.trim_start());
                }
                return;
            }
        }
        self.current_spans.push(StyledSpan {
            text: collapsed,
            bold: style.bold,
            italic: style.italic,
            code: style.code,
            link_url: style.link_url.clone(),
        });
    }

    fn walk_children(&mut self, parent: ElementRef<'_>, style: InlineStyle, list_depth: usize) {
        for child in parent.children() {
            match child.value() {
                Node::Text(text) => {
                    self.push_text(&text.text, &style);
                }
                Node::Element(_) => {
                    if let Some(el) = ElementRef::wrap(child) {
                        self.walk_element(el, style.clone(), list_depth);
                    }
                }
                _ => {}
            }
        }
    }

    fn walk_element(&mut self, el: ElementRef<'_>, style: InlineStyle, list_depth: usize) {
        let tag = el.value().name().to_ascii_lowercase();

        // Skip non-content / invisible tags
        if matches!(
            tag.as_str(),
            "style" | "script" | "head" | "title" | "meta" | "link" | "noscript" | "svg"
        ) {
            return;
        }

        if is_hidden_element(el) {
            return;
        }

        // Foldable quote detection (Gmail, Yahoo, Outlook).
        // If no preceding content exists (e.g. a forwarded email whose entire body sits
        // inside `<div class="gmail_quote">`), render its children inline instead of
        // collapsing the entire message to nothing.
        if is_foldable_quote_container(el, &tag) {
            self.flush_paragraph();
            if self.blocks.is_empty() {
                self.walk_children(el, style, list_depth);
                self.flush_paragraph();
                return;
            }
            let (header, lines) = extract_quote_container_lines(el);
            if !lines.is_empty() || header.is_some() {
                let preview = build_quote_preview(header.as_deref(), &lines);
                self.blocks.push(ContentBlock::FoldableQuote {
                    header,
                    preview,
                    lines,
                });
            }
            return;
        }

        match tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush_paragraph();
                let level = tag[1..].parse::<u8>().unwrap_or(1);
                let mut inner_style = style.clone();
                inner_style.bold = true;
                self.walk_children(el, inner_style, list_depth);
                let spans = normalize_spans(std::mem::take(&mut self.current_spans));
                if !spans.is_empty() {
                    self.blocks.push(ContentBlock::Heading { level, spans });
                }
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "aside" => {
                self.flush_paragraph();
                self.walk_children(el, style, list_depth);
                self.flush_paragraph();
            }
            "br" => {
                self.flush_paragraph();
            }
            "hr" => {
                self.flush_paragraph();
                self.blocks.push(ContentBlock::HorizontalRule);
            }
            "strong" | "b" => {
                let mut next = style;
                next.bold = true;
                self.walk_children(el, next, list_depth);
            }
            "em" | "i" => {
                let mut next = style;
                next.italic = true;
                self.walk_children(el, next, list_depth);
            }
            "code" | "tt" | "kbd" => {
                let mut next = style;
                next.code = true;
                self.walk_children(el, next, list_depth);
            }
            "pre" => {
                self.flush_paragraph();
                let content = el.text().collect::<String>();
                let trimmed = content.trim_matches('\n').to_string();
                if !trimmed.is_empty() {
                    self.blocks.push(ContentBlock::CodeBlock {
                        language: None,
                        content: trimmed,
                    });
                }
            }
            "a" => {
                let href = el.value().attr("href").map(str::trim).unwrap_or("");
                let label = el.text().collect::<String>();
                let mut next = style;
                if !href.is_empty() && !href.starts_with("javascript:") && !href.starts_with('#') {
                    self.record_link(&label, href);
                    next.link_url = Some(href.to_string());
                }
                self.walk_children(el, next, list_depth);
            }
            "ul" | "ol" => {
                self.flush_paragraph();
                let ordered = tag == "ol";
                let mut item_idx = 1usize;
                for child in el.children() {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        if child_el.value().name().eq_ignore_ascii_case("li") {
                            self.walk_list_item(
                                child_el,
                                ordered,
                                if ordered { Some(item_idx) } else { None },
                                list_depth,
                                style.clone(),
                            );
                            item_idx += 1;
                        } else {
                            self.walk_element(child_el, style.clone(), list_depth + 1);
                        }
                    }
                }
            }
            "li" => {
                self.walk_list_item(el, false, None, list_depth, style);
            }
            "blockquote" => {
                self.flush_paragraph();
                let mut sub = HtmlParseContext::default();
                sub.walk_children(el, style, list_depth);
                sub.flush_paragraph();
                for link in sub.links {
                    self.record_link(&link.label, &link.url);
                }
                if !sub.blocks.is_empty() {
                    self.blocks.push(ContentBlock::BlockQuote(sub.blocks));
                }
            }
            "table" => {
                self.flush_paragraph();
                if is_data_table(el) {
                    if let Some(table) = extract_data_table(el, self) {
                        self.blocks.push(ContentBlock::Table(table));
                        return;
                    }
                }
                // Layout wrapper table: flatten cells vertically
                self.flatten_layout_table(el, style, list_depth);
            }
            "img" => {
                if is_tracking_or_spacer_image(el) {
                    return;
                }
                let src = el.value().attr("src").unwrap_or("").trim().to_string();
                let alt = el
                    .value()
                    .attr("alt")
                    .map(collapse_whitespace)
                    .unwrap_or_default();
                let is_cid = src.to_ascii_lowercase().starts_with("cid:");
                let generic_alt = is_generic_decorative_alt(&alt);
                if !is_cid && (alt.is_empty() || generic_alt) {
                    return;
                }
                if !alt.is_empty() || is_cid {
                    self.flush_paragraph();
                    self.blocks.push(ContentBlock::Image { alt, src });
                }
            }
            _ => {
                self.walk_children(el, style, list_depth);
            }
        }
    }

    fn walk_list_item(
        &mut self,
        el: ElementRef<'_>,
        ordered: bool,
        index: Option<usize>,
        depth: usize,
        style: InlineStyle,
    ) {
        self.flush_paragraph();
        let mut nested_lists = Vec::new();
        for child in el.children() {
            match child.value() {
                Node::Text(text) => {
                    self.push_text(&text.text, &style);
                }
                Node::Element(_) => {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        let cname = child_el.value().name().to_ascii_lowercase();
                        if cname == "ul" || cname == "ol" {
                            nested_lists.push(child_el);
                        } else {
                            self.walk_element(child_el, style.clone(), depth);
                        }
                    }
                }
                _ => {}
            }
        }
        let spans = normalize_spans(std::mem::take(&mut self.current_spans));
        if !spans.is_empty() {
            self.blocks.push(ContentBlock::ListItem {
                ordered,
                index,
                depth,
                spans,
            });
        }
        for nested in nested_lists {
            self.walk_element(nested, style.clone(), depth + 1);
        }
    }

    fn flatten_layout_table(
        &mut self,
        table: ElementRef<'_>,
        style: InlineStyle,
        list_depth: usize,
    ) {
        for child in table.children() {
            if let Some(el) = ElementRef::wrap(child) {
                let name = el.value().name().to_ascii_lowercase();
                match name.as_str() {
                    "thead" | "tbody" | "tfoot" | "tr" => {
                        self.flatten_layout_table(el, style.clone(), list_depth);
                    }
                    "td" | "th" => {
                        self.flush_paragraph();
                        self.walk_children(el, style.clone(), list_depth);
                        self.flush_paragraph();
                    }
                    _ => self.walk_element(el, style.clone(), list_depth),
                }
            }
        }
    }
}

fn is_hidden_element(el: ElementRef<'_>) -> bool {
    if el.value().attr("hidden").is_some() {
        return true;
    }
    if let Some(style) = el.value().attr("style") {
        let lower = style.to_ascii_lowercase().replace(' ', "");
        if lower.contains("display:none") || lower.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

/// Detect 1x1 tracking pixels and decorative spacer/icon images.
pub fn is_tracking_or_spacer_image(el: ElementRef<'_>) -> bool {
    let width = parse_pixel_attr(el.value().attr("width"))
        .or_else(|| parse_style_px(el.value().attr("style"), "width"));
    let height = parse_pixel_attr(el.value().attr("height"))
        .or_else(|| parse_style_px(el.value().attr("style"), "height"));

    let src = el.value().attr("src").unwrap_or("").to_ascii_lowercase();
    let alt = el.value().attr("alt").unwrap_or("").trim();
    let is_cid = src.starts_with("cid:");

    // Explicit tiny dimensions (0x0, 1x1, 2x2, 3x3) or 1px tall/wide spacer
    if let (Some(w), Some(h)) = (width, height) {
        if w <= 3 || h <= 3 {
            return true;
        }
        // Small icon/bullet/badge without descriptive alt text
        if !is_cid && w <= 48 && h <= 48 && (alt.is_empty() || is_generic_decorative_alt(alt)) {
            return true;
        }
    } else if width.is_some_and(|w| w <= 2) || height.is_some_and(|h| h <= 2) {
        return true;
    }

    // Known tracking pixel & spacer URL patterns
    let tracking_patterns = [
        "spacer.gif",
        "spacer.png",
        "blank.gif",
        "clear.gif",
        "pixel.gif",
        "pixel.png",
        "1x1.",
        "/open?",
        "/wf/open?",
        "/track/open",
        "/tracking/",
        "list-manage.com/track/open",
        "mandrillapp.com/track/open",
        "sendgrid.net/wf/open",
        "mailgun.org/o/",
    ];
    if tracking_patterns.iter().any(|pat| src.contains(pat)) {
        return true;
    }

    // Decorative image with role="presentation" and empty alt
    let role = el.value().attr("role").unwrap_or("");
    (role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none"))
        && alt.is_empty()
}

fn is_generic_decorative_alt(alt: &str) -> bool {
    let lower = alt.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "image" | "img" | "icon" | "logo" | "spacer" | "pixel" | "divider" | "bullet"
    )
}

fn parse_pixel_attr(val: Option<&str>) -> Option<u32> {
    let raw = val?.trim().to_ascii_lowercase();
    let digits = raw.strip_suffix("px").unwrap_or(&raw).trim();
    digits.parse::<u32>().ok()
}

fn parse_style_px(style: Option<&str>, prop: &str) -> Option<u32> {
    let style = style?;
    for decl in style.split(';') {
        let mut parts = decl.splitn(2, ':');
        let k = parts.next()?.trim();
        let v = parts.next()?.trim();
        if k.eq_ignore_ascii_case(prop) {
            return parse_pixel_attr(Some(v));
        }
    }
    None
}

/// Heuristic distinguishing genuine data `<table>`s from HTML email layout wrapper tables.
pub fn is_data_table(table: ElementRef<'_>) -> bool {
    // Explicit presentation role -> layout table
    if let Some(role) = table.value().attr("role") {
        if role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none") {
            return false;
        }
    }

    // Nested <table> inside -> outer table is a layout wrapper
    let nested_table_sel = Selector::parse("table").expect("valid selector");
    if table.select(&nested_table_sel).next().is_some() {
        return false;
    }

    let rows = direct_table_rows(table);
    if rows.is_empty() {
        return false;
    }

    let mut has_th = false;
    let mut max_cols = 0usize;
    let mut total_cells = 0usize;
    let mut empty_cells = 0usize;
    let mut max_cell_len = 0usize;

    for row in &rows {
        let cells = direct_row_cells(*row);
        max_cols = max_cols.max(cells.len());
        for cell in cells {
            total_cells += 1;
            if cell.value().name().eq_ignore_ascii_case("th") {
                has_th = true;
            }
            let txt = collapse_whitespace(&cell.text().collect::<String>());
            if txt.is_empty() {
                empty_cells += 1;
            } else {
                max_cell_len = max_cell_len.max(txt.len());
            }
        }
    }

    // Single-column tables are always layout wrappers
    if max_cols < 2 {
        return false;
    }

    // If table has explicit <th> headers and at least 2 columns, it's a data table
    if has_th {
        return true;
    }

    // Otherwise require >= 2 rows, >= 2 columns, not mostly empty spacers, and concise cells
    if rows.len() < 2 {
        return false;
    }
    if total_cells > 0 && (empty_cells * 100 / total_cells) > 60 {
        return false;
    }
    if max_cell_len > 240 {
        return false;
    }

    true
}

fn direct_table_rows(table: ElementRef<'_>) -> Vec<ElementRef<'_>> {
    let mut rows = Vec::new();
    for child in table.children() {
        if let Some(el) = ElementRef::wrap(child) {
            let name = el.value().name().to_ascii_lowercase();
            if name == "tr" {
                rows.push(el);
            } else if matches!(name.as_str(), "thead" | "tbody" | "tfoot") {
                for sub in el.children() {
                    if let Some(sub_el) = ElementRef::wrap(sub) {
                        if sub_el.value().name().eq_ignore_ascii_case("tr") {
                            rows.push(sub_el);
                        }
                    }
                }
            }
        }
    }
    rows
}

fn direct_row_cells(row: ElementRef<'_>) -> Vec<ElementRef<'_>> {
    row.children()
        .filter_map(ElementRef::wrap)
        .filter(|el| {
            let name = el.value().name();
            name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th")
        })
        .collect()
}

fn extract_data_table(table: ElementRef<'_>, ctx: &mut HtmlParseContext) -> Option<DataTable> {
    let rows = direct_table_rows(table);
    if rows.is_empty() {
        return None;
    }

    // Record any links inside the table cells
    let a_sel = Selector::parse("a[href]").expect("valid selector");
    for a in table.select(&a_sel) {
        if let Some(href) = a.value().attr("href") {
            let label = a.text().collect::<String>();
            ctx.record_link(&label, href);
        }
    }

    let mut headers = Vec::new();
    let mut body_rows = Vec::new();

    for (idx, row) in rows.iter().enumerate() {
        let cells = direct_row_cells(*row);
        let is_header_row = idx == 0
            && !cells.is_empty()
            && cells
                .iter()
                .all(|c| c.value().name().eq_ignore_ascii_case("th"));
        let values: Vec<String> = cells
            .iter()
            .map(|c| collapse_whitespace(&c.text().collect::<String>()))
            .collect();

        if values.iter().all(|v| v.is_empty()) {
            continue;
        }
        if is_header_row {
            headers = values;
        } else {
            body_rows.push(values);
        }
    }

    if headers.is_empty() && body_rows.is_empty() {
        return None;
    }
    Some(DataTable {
        headers,
        rows: body_rows,
    })
}

fn is_foldable_quote_container(el: ElementRef<'_>, tag: &str) -> bool {
    let class = el.value().attr("class").unwrap_or("").to_ascii_lowercase();
    let id = el.value().attr("id").unwrap_or("").to_ascii_lowercase();

    if tag == "blockquote" && class.contains("gmail_quote") {
        return true;
    }
    if tag == "div"
        && (class.contains("gmail_quote")
            || class.contains("gmail_extra")
            || class.contains("yahoo_quoted")
            || id == "appendonsend"
            || id == "divrplyfwdmsg")
    {
        return true;
    }
    false
}

fn extract_quote_container_lines(el: ElementRef<'_>) -> (Option<String>, Vec<String>) {
    let raw_text = el.text().collect::<String>();
    let mut lines: Vec<String> = raw_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();

    let header = if lines
        .first()
        .is_some_and(|first| is_quote_attribution_line(first))
    {
        Some(lines.remove(0))
    } else {
        None
    };

    (header, lines)
}

fn fold_inline_text_quotes(blocks: Vec<ContentBlock>) -> Vec<ContentBlock> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut iter = blocks.into_iter().peekable();

    while let Some(block) = iter.next() {
        if let ContentBlock::Paragraph(ref spans) = block {
            let text = spans_to_plain_text(spans);
            let trimmed = text.trim();
            if is_quote_attribution_line(trimmed) {
                let mut lines = Vec::new();
                if let Some(next_block) = iter.peek() {
                    match next_block {
                        ContentBlock::FoldableQuote { lines: q_lines, .. } => {
                            lines.extend(q_lines.clone());
                            iter.next();
                        }
                        ContentBlock::BlockQuote(inner) => {
                            for b in inner {
                                lines.push(block_to_summary_text(b));
                            }
                            iter.next();
                        }
                        _ => {}
                    }
                }
                if !lines.is_empty() {
                    let header = trimmed.to_string();
                    let preview = build_quote_preview(Some(&header), &lines);
                    out.push(ContentBlock::FoldableQuote {
                        header: Some(header),
                        preview,
                        lines,
                    });
                    continue;
                }
            }
        }
        out.push(block);
    }

    out
}

fn spans_to_plain_text(spans: &[StyledSpan]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

fn block_to_summary_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Paragraph(s) | ContentBlock::Heading { spans: s, .. } => {
            spans_to_plain_text(s)
        }
        ContentBlock::ListItem { spans, .. } => format!("- {}", spans_to_plain_text(spans)),
        ContentBlock::CodeBlock { content, .. } => content.clone(),
        ContentBlock::BlockQuote(inner) => inner
            .iter()
            .map(block_to_summary_text)
            .collect::<Vec<_>>()
            .join("\n"),
        ContentBlock::FoldableQuote { lines, .. } => lines.join("\n"),
        ContentBlock::Table(t) => t.render_box_lines().join("\n"),
        ContentBlock::HorizontalRule => "---".to_string(),
        ContentBlock::Image { alt, .. } => format!("[image: {alt}]"),
    }
}

pub fn is_quote_attribution_line(line: &str) -> bool {
    static ON_WROTE_RE: OnceLock<Regex> = OnceLock::new();
    let re = ON_WROTE_RE.get_or_init(|| {
        Regex::new(r"(?i)^on\s+.+\s+wrote:\s*$").expect("valid quote attribution regex")
    });
    re.is_match(line.trim())
}

fn is_original_message_separator(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.contains("-----original message-----") || lower.contains("---------- forwarded message")
}

fn build_quote_preview(header: Option<&str>, lines: &[String]) -> String {
    if let Some(h) = header {
        return format!("{h} ({} lines)", lines.len());
    }
    let first = lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().trim_start_matches('>').trim())
        .unwrap_or("quoted text");
    let snippet: String = first.chars().take(60).collect();
    format!("{snippet} ({} lines)", lines.len())
}

fn normalize_spans(spans: Vec<StyledSpan>) -> Vec<StyledSpan> {
    let mut out = Vec::new();
    for mut s in spans {
        if out.is_empty() {
            s.text = s.text.trim_start().to_string();
        }
        if !s.text.is_empty() {
            out.push(s);
        }
    }
    while let Some(last) = out.last_mut() {
        let trimmed = last.text.trim_end().to_string();
        if trimmed.is_empty() {
            out.pop();
        } else {
            last.text = trimmed;
            break;
        }
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collapse_whitespace_preserving_edges(s: &str) -> String {
    let leading = s.chars().next().is_some_and(char::is_whitespace);
    let trailing = s.chars().last().is_some_and(char::is_whitespace);
    let core = collapse_whitespace(s);
    if core.is_empty() {
        return if leading || trailing {
            " ".to_string()
        } else {
            String::new()
        };
    }
    let mut out = String::with_capacity(core.len() + 2);
    if leading {
        out.push(' ');
    }
    out.push_str(&core);
    if trailing {
        out.push(' ');
    }
    out
}

fn url_regex() -> &'static Regex {
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s<>"'\)\]]+"#).expect("valid url regex"))
}

fn extract_urls_from_text(text: &str, links: &mut Vec<ExtractedLink>, seen: &mut HashSet<String>) {
    for mat in url_regex().find_iter(text) {
        let url = mat.as_str().trim_end_matches(['.', ',', ';', ':']);
        if seen.insert(url.to_string()) {
            links.push(ExtractedLink {
                label: url.to_string(),
                url: url.to_string(),
            });
        }
    }
}

fn linkify_plain_text(text: &str) -> Vec<StyledSpan> {
    let mut spans = Vec::new();
    let mut last_end = 0;
    for mat in url_regex().find_iter(text) {
        if mat.start() > last_end {
            spans.push(StyledSpan::plain(&text[last_end..mat.start()]));
        }
        let raw = mat.as_str();
        let trimmed = raw.trim_end_matches(['.', ',', ';', ':']);
        spans.push(StyledSpan {
            text: trimmed.to_string(),
            bold: false,
            italic: false,
            code: false,
            link_url: Some(trimmed.to_string()),
        });
        let consumed_end = mat.start() + trimmed.len();
        last_end = consumed_end;
    }
    if last_end < text.len() {
        spans.push(StyledSpan::plain(&text[last_end..]));
    }
    normalize_spans(spans)
}

/// Unflow RFC 3676 `text/plain; format=flowed` content.
///
/// - Removes RFC 3676 space-stuffing (a single leading space after optional quote markers).
/// - Joins soft-wrapped lines ending with `' '` when the next line shares the same quote depth
///   (stripping the trailing space when `delsp == true`).
/// - Preserves the `-- ` signature delimiter as a fixed line and keeps quote-level boundaries intact.
pub fn unflow_rfc3676(text: &str, delsp: bool) -> String {
    let normalized = text.replace("\r\n", "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(raw_lines.len());

    // Keep track of an in-progress flowed paragraph: (quote_depth, accumulated_body)
    let mut current: Option<(usize, String)> = None;

    for raw in raw_lines {
        let quote_depth = raw.bytes().take_while(|&b| b == b'>').count();
        let after_quotes = &raw[quote_depth..];
        // Space-stuffing removal: strip a single leading space if present.
        let unstuffed = after_quotes.strip_prefix(' ').unwrap_or(after_quotes);

        let is_sig_delimiter = unstuffed == "-- ";
        let is_flowed = !is_sig_delimiter && unstuffed.ends_with(' ');

        if let Some((cur_depth, mut acc)) = current.take() {
            if cur_depth == quote_depth && !is_sig_delimiter {
                if is_flowed {
                    let piece = if delsp {
                        &unstuffed[..unstuffed.len() - 1]
                    } else {
                        unstuffed
                    };
                    acc.push_str(piece);
                    current = Some((cur_depth, acc));
                } else {
                    acc.push_str(unstuffed);
                    out_lines.push(format_rfc3676_line(cur_depth, &acc));
                }
                continue;
            } else {
                // Quote depth changed or signature delimiter started -> flush previous paragraph
                out_lines.push(format_rfc3676_line(cur_depth, &acc));
            }
        }

        if is_flowed {
            let piece = if delsp {
                &unstuffed[..unstuffed.len() - 1]
            } else {
                unstuffed
            };
            current = Some((quote_depth, piece.to_string()));
        } else {
            out_lines.push(format_rfc3676_line(quote_depth, unstuffed));
        }
    }

    if let Some((cur_depth, acc)) = current {
        out_lines.push(format_rfc3676_line(cur_depth, &acc));
    }

    // Preserve absence of trailing blank line if input ended with a single '\n'
    if normalized.ends_with('\n') && out_lines.last().is_some_and(|l| l.is_empty()) {
        out_lines.pop();
    }

    out_lines.join("\n")
}

fn format_rfc3676_line(quote_depth: usize, content: &str) -> String {
    if quote_depth == 0 {
        content.to_string()
    } else if content.is_empty() {
        ">".repeat(quote_depth)
    } else {
        format!("{} {content}", ">".repeat(quote_depth))
    }
}

/// Syntax token category for `highlight_code_line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Macro,
    Punctuation,
    Plain,
}

/// Language-aware single-line syntax tokenizer for code blocks.
///
/// Concatenating the returned token strings always reproduces `line` losslessly.
pub fn highlight_code_line(line: &str, lang: Option<&str>) -> Vec<(String, CodeTokenKind)> {
    let lang_lc = lang
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let hash_comments = matches!(
        lang_lc.as_str(),
        "" | "py" | "python" | "sh" | "bash" | "zsh" | "shell" | "toml" | "yaml" | "yml" | "rb"
    );
    let slash_comments = !matches!(lang_lc.as_str(), "py" | "python" | "toml" | "yaml" | "yml");
    let dash_comments = matches!(lang_lc.as_str(), "sql" | "lua" | "haskell" | "hs");

    let mut tokens: Vec<(String, CodeTokenKind)> = Vec::new();
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut i = 0;

    let push_tok = |tokens: &mut Vec<(String, CodeTokenKind)>, s: &str, kind: CodeTokenKind| {
        if s.is_empty() {
            return;
        }
        if let Some((last_s, last_k)) = tokens.last_mut() {
            if *last_k == kind && kind == CodeTokenKind::Plain {
                last_s.push_str(s);
                return;
            }
        }
        tokens.push((s.to_string(), kind));
    };

    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        let rest = &line[byte_idx..];

        // Line comments
        if (slash_comments && rest.starts_with("//"))
            || (dash_comments && rest.starts_with("--"))
            || (hash_comments && ch == '#' && !rest.starts_with("#[") && !rest.starts_with("#!["))
        {
            push_tok(&mut tokens, rest, CodeTokenKind::Comment);
            break;
        }

        // Whitespace
        if ch.is_whitespace() {
            let start = byte_idx;
            i += 1;
            while i < chars.len() && chars[i].1.is_whitespace() {
                i += 1;
            }
            let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
            push_tok(&mut tokens, &line[start..end], CodeTokenKind::Plain);
            continue;
        }

        // Strings: "...", '...', `...` (avoid mistaking Rust lifetime `'a` for a string)
        if ch == '"' || ch == '`' || (ch == '\'' && looks_like_quoted_literal(rest)) {
            let quote = ch;
            let start = byte_idx;
            i += 1;
            let mut escaped = false;
            while i < chars.len() {
                let c = chars[i].1;
                i += 1;
                if escaped {
                    escaped = false;
                } else if c == '\\' && quote != '`' {
                    escaped = true;
                } else if c == quote {
                    break;
                }
            }
            let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
            push_tok(&mut tokens, &line[start..end], CodeTokenKind::String);
            continue;
        }

        // Numbers
        if ch.is_ascii_digit() {
            let start = byte_idx;
            i += 1;
            while i < chars.len() {
                let c = chars[i].1;
                if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
                    i += 1;
                } else {
                    break;
                }
            }
            let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
            push_tok(&mut tokens, &line[start..end], CodeTokenKind::Number);
            continue;
        }

        // Identifiers, keywords, types, macros
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = byte_idx;
            i += 1;
            while i < chars.len() && (chars[i].1.is_ascii_alphanumeric() || chars[i].1 == '_') {
                i += 1;
            }
            // Check for Rust-style macro invocation `ident!`
            if i < chars.len() && chars[i].1 == '!' {
                i += 1;
                let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
                push_tok(&mut tokens, &line[start..end], CodeTokenKind::Macro);
                continue;
            }
            let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
            let word = &line[start..end];
            let kind = classify_identifier(word, &lang_lc);
            push_tok(&mut tokens, word, kind);
            continue;
        }

        // Punctuation
        if ch.is_ascii_punctuation() {
            let start = byte_idx;
            i += 1;
            let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
            push_tok(&mut tokens, &line[start..end], CodeTokenKind::Punctuation);
            continue;
        }

        let start = byte_idx;
        i += 1;
        let end = chars.get(i).map(|(b, _)| *b).unwrap_or(line.len());
        push_tok(&mut tokens, &line[start..end], CodeTokenKind::Plain);
    }

    tokens
}

fn looks_like_quoted_literal(rest: &str) -> bool {
    let mut chars = rest.chars();
    let Some('\'') = chars.next() else {
        return false;
    };
    let mut escaped = false;
    for ch in chars {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '\'' {
            return true;
        }
    }
    false
}

fn classify_identifier(word: &str, lang: &str) -> CodeTokenKind {
    let is_kw = match lang {
        "sql" => matches!(
            word.to_ascii_uppercase().as_str(),
            "SELECT"
                | "FROM"
                | "WHERE"
                | "INSERT"
                | "INTO"
                | "UPDATE"
                | "DELETE"
                | "JOIN"
                | "LEFT"
                | "RIGHT"
                | "INNER"
                | "ON"
                | "GROUP"
                | "ORDER"
                | "BY"
                | "LIMIT"
                | "AS"
                | "AND"
                | "OR"
                | "NOT"
                | "NULL"
                | "CREATE"
                | "TABLE"
                | "VALUES"
        ),
        _ => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "match"
                | "if"
                | "else"
                | "for"
                | "while"
                | "loop"
                | "in"
                | "return"
                | "break"
                | "continue"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "where"
                | "const"
                | "static"
                | "type"
                | "unsafe"
                | "extern"
                | "crate"
                | "self"
                | "Self"
                | "super"
                | "true"
                | "false"
                | "def"
                | "class"
                | "import"
                | "from"
                | "as"
                | "pass"
                | "None"
                | "True"
                | "False"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "yield"
                | "lambda"
                | "elif"
                | "function"
                | "var"
                | "export"
                | "default"
                | "interface"
                | "extends"
                | "implements"
                | "new"
                | "this"
                | "null"
                | "undefined"
                | "func"
                | "package"
                | "defer"
                | "go"
                | "chan"
                | "select"
                | "case"
                | "switch"
                | "nil"
                | "fi"
                | "then"
                | "do"
                | "done"
                | "esac"
        ),
    };
    if is_kw {
        return CodeTokenKind::Keyword;
    }

    let is_primitive_type = matches!(
        word,
        "bool"
            | "char"
            | "str"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "int"
            | "float"
            | "void"
            | "string"
            | "number"
            | "boolean"
            | "any"
    );
    if is_primitive_type {
        return CodeTokenKind::Type;
    }

    // CamelCase type names (starts with uppercase ASCII and has at least one lowercase char)
    if word.starts_with(|c: char| c.is_ascii_uppercase())
        && word.chars().any(|c| c.is_ascii_lowercase())
    {
        return CodeTokenKind::Type;
    }

    CodeTokenKind::Plain
}

/// Case-insensitive local search across a thread's subject, senders, snippet, and (when full
/// bodies are hydrated) decoded message bodies.
///
/// When `include_quotes` is `false`, `ContentBlock::FoldableQuote` blocks (and `> ...` quoted
/// history) are excluded from body matching. Gracefully falls back to metadata/snippet matching
/// when a thread only has metadata loaded.
pub fn thread_matches_body_query(
    thread: &crate::gmail::Thread,
    query: &str,
    include_quotes: bool,
) -> bool {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return true;
    }

    if thread.subject().to_ascii_lowercase().contains(&needle)
        || thread.snippet().to_ascii_lowercase().contains(&needle)
    {
        return true;
    }

    for msg in &thread.messages {
        if msg.subject().to_ascii_lowercase().contains(&needle)
            || msg.from().to_ascii_lowercase().contains(&needle)
            || msg.to().to_ascii_lowercase().contains(&needle)
            || msg.cc().to_ascii_lowercase().contains(&needle)
            || msg.snippet.to_ascii_lowercase().contains(&needle)
        {
            return true;
        }
    }

    if !thread.has_full_bodies() {
        return false;
    }

    for msg in &thread.messages {
        let bodies = msg.extract_bodies();
        let parsed = parse_message_body(bodies.html.as_deref(), bodies.plain.as_deref());
        if blocks_contain_query(&parsed.blocks, &needle, include_quotes) {
            return true;
        }
    }

    false
}

fn blocks_contain_query(blocks: &[ContentBlock], needle: &str, include_quotes: bool) -> bool {
    for block in blocks {
        match block {
            ContentBlock::Heading { spans, .. }
            | ContentBlock::Paragraph(spans)
            | ContentBlock::ListItem { spans, .. } => {
                if spans_to_plain_text(spans)
                    .to_ascii_lowercase()
                    .contains(needle)
                {
                    return true;
                }
            }
            ContentBlock::CodeBlock { content, .. } => {
                if content.to_ascii_lowercase().contains(needle) {
                    return true;
                }
            }
            ContentBlock::Table(t) => {
                if t.headers
                    .iter()
                    .any(|h| h.to_ascii_lowercase().contains(needle))
                    || t.rows
                        .iter()
                        .any(|r| r.iter().any(|c| c.to_ascii_lowercase().contains(needle)))
                {
                    return true;
                }
            }
            ContentBlock::BlockQuote(inner) => {
                if blocks_contain_query(inner, needle, include_quotes) {
                    return true;
                }
            }
            ContentBlock::FoldableQuote { header, lines, .. } => {
                if include_quotes
                    && (header
                        .as_deref()
                        .is_some_and(|h| h.to_ascii_lowercase().contains(needle))
                        || lines
                            .iter()
                            .any(|l| l.to_ascii_lowercase().contains(needle)))
                {
                    return true;
                }
            }
            ContentBlock::Image { alt, .. } => {
                if alt.to_ascii_lowercase().contains(needle) {
                    return true;
                }
            }
            ContentBlock::HorizontalRule => {}
        }
    }
    false
}

/// Split an HTML draft/message body at the first `<div ... class="...gmail_quote..." ...>`
/// container, returning `(editable_main_html, Some(quote_html))` or `(html.to_string(), None)`.
pub fn split_gmail_quote_html(html: &str) -> (String, Option<String>) {
    static QUOTE_DIV_RE: OnceLock<Regex> = OnceLock::new();
    let re = QUOTE_DIV_RE.get_or_init(|| {
        Regex::new(r#"(?i)<div\b[^>]*\bclass\s*=\s*(?:"[^"]*\bgmail_quote\b[^"]*"|'[^']*\bgmail_quote\b[^']*'|\bgmail_quote\b)[^>]*>"#)
            .expect("valid gmail_quote regex")
    });
    if let Some(mat) = re.find(html) {
        let main = html[..mat.start()].trim().to_string();
        let quote = html[mat.start()..].trim().to_string();
        if !quote.is_empty() {
            return (main, Some(quote));
        }
    }
    (html.to_string(), None)
}

/// Convert an HTML draft body into clean editable Markdown (`h1`-`h6`, `**bold**`, `*italic*`,
/// `~~strikethrough~~`, inline/fenced code, `[text](href)` links, lists, blockquotes).
pub fn html_to_editable_markdown(html: &str) -> String {
    let doc = Html::parse_document(html);
    let mut out = String::new();
    let body_sel = Selector::parse("body").expect("valid body selector");
    if let Some(body) = doc.select(&body_sel).next() {
        render_md_children(body, &mut out, 0);
    } else {
        render_md_children(doc.root_element(), &mut out, 0);
    }

    // Collapse runs of >2 newlines and trim leading/trailing blank lines
    let mut cleaned = String::with_capacity(out.len());
    let mut consecutive_nl = 0usize;
    for ch in out.chars() {
        if ch == '\n' {
            consecutive_nl += 1;
            if consecutive_nl <= 2 {
                cleaned.push('\n');
            }
        } else {
            consecutive_nl = 0;
            cleaned.push(ch);
        }
    }
    cleaned.trim().to_string()
}

fn render_md_children(parent: ElementRef<'_>, out: &mut String, list_depth: usize) {
    for child in parent.children() {
        match child.value() {
            Node::Text(t) => {
                let text = collapse_whitespace_preserving_edges(&t.text);
                if !text.is_empty() {
                    if text == " " && (out.is_empty() || out.ends_with(['\n', ' '])) {
                        continue;
                    }
                    out.push_str(&text);
                }
            }
            Node::Element(_) => {
                if let Some(el) = ElementRef::wrap(child) {
                    render_md_element(el, out, list_depth);
                }
            }
            _ => {}
        }
    }
}

fn render_md_element(el: ElementRef<'_>, out: &mut String, list_depth: usize) {
    let tag = el.value().name().to_ascii_lowercase();
    if matches!(
        tag.as_str(),
        "style" | "script" | "head" | "title" | "meta" | "link" | "noscript"
    ) {
        return;
    }

    match tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            ensure_blank_line(out);
            let level = tag[1..].parse::<usize>().unwrap_or(1).clamp(1, 6);
            for _ in 0..level {
                out.push('#');
            }
            out.push(' ');
            let mut inner = String::new();
            render_md_children(el, &mut inner, list_depth);
            out.push_str(inner.trim());
            out.push_str("\n\n");
        }
        "p" | "div" => {
            ensure_blank_line(out);
            let before = out.len();
            render_md_children(el, out, list_depth);
            if out.len() > before {
                ensure_blank_line(out);
            }
        }
        "br" => {
            out.push('\n');
        }
        "hr" => {
            ensure_blank_line(out);
            out.push_str("---\n\n");
        }
        "strong" | "b" => {
            let mut inner = String::new();
            render_md_children(el, &mut inner, list_depth);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                out.push_str("**");
                out.push_str(trimmed);
                out.push_str("**");
            }
        }
        "em" | "i" => {
            let mut inner = String::new();
            render_md_children(el, &mut inner, list_depth);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                out.push('*');
                out.push_str(trimmed);
                out.push('*');
            }
        }
        "del" | "s" | "strike" => {
            let mut inner = String::new();
            render_md_children(el, &mut inner, list_depth);
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                out.push_str("~~");
                out.push_str(trimmed);
                out.push_str("~~");
            }
        }
        "code" => {
            let text = el.text().collect::<String>();
            if !text.is_empty() {
                out.push('`');
                out.push_str(&text);
                out.push('`');
            }
        }
        "pre" => {
            ensure_blank_line(out);
            let code = el.text().collect::<String>();
            let trimmed = code.trim_matches('\n');
            out.push_str("```\n");
            out.push_str(trimmed);
            out.push_str("\n```\n\n");
        }
        "a" => {
            let href = el.value().attr("href").map(str::trim).unwrap_or("");
            let mut inner = String::new();
            render_md_children(el, &mut inner, list_depth);
            let label = inner.trim();
            if !href.is_empty() && !href.starts_with("javascript:") {
                if label.is_empty() || label == href {
                    out.push_str(href);
                } else {
                    out.push('[');
                    out.push_str(label);
                    out.push_str("](");
                    out.push_str(href);
                    out.push(')');
                }
            } else {
                out.push_str(label);
            }
        }
        "ul" | "ol" => {
            let ordered = tag == "ol";
            if list_depth == 0 {
                ensure_blank_line(out);
            } else if !out.ends_with('\n') {
                out.push('\n');
            }
            let mut idx = 1usize;
            for child in el.children() {
                if let Some(li) = ElementRef::wrap(child) {
                    if li.value().name().eq_ignore_ascii_case("li") {
                        for _ in 0..list_depth {
                            out.push_str("  ");
                        }
                        if ordered {
                            out.push_str(&format!("{idx}. "));
                            idx += 1;
                        } else {
                            out.push_str("- ");
                        }
                        let mut item_buf = String::new();
                        let mut nested = Vec::new();
                        for li_child in li.children() {
                            if let Some(sub) = ElementRef::wrap(li_child) {
                                let sn = sub.value().name().to_ascii_lowercase();
                                if sn == "ul" || sn == "ol" {
                                    nested.push(sub);
                                    continue;
                                }
                            }
                            match li_child.value() {
                                Node::Text(t) => {
                                    let txt = collapse_whitespace_preserving_edges(&t.text);
                                    if !txt.is_empty() {
                                        item_buf.push_str(&txt);
                                    }
                                }
                                Node::Element(_) => {
                                    if let Some(sub_el) = ElementRef::wrap(li_child) {
                                        render_md_element(sub_el, &mut item_buf, list_depth + 1);
                                    }
                                }
                                _ => {}
                            }
                        }
                        out.push_str(item_buf.trim());
                        out.push('\n');
                        for n in nested {
                            render_md_element(n, out, list_depth + 1);
                        }
                    }
                }
            }
            if list_depth == 0 {
                out.push('\n');
            }
        }
        "blockquote" => {
            ensure_blank_line(out);
            let mut inner = String::new();
            render_md_children(el, &mut inner, list_depth);
            for line in inner.trim().lines() {
                out.push_str("> ");
                out.push_str(line.trim());
                out.push('\n');
            }
            out.push('\n');
        }
        _ => {
            render_md_children(el, out, list_depth);
        }
    }
}

fn ensure_blank_line(out: &mut String) {
    if out.is_empty() {
        return;
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_rendering_and_tracking_pixel_stripping() {
        let html = r#"
        <html>
          <head><style>.x { color: red; }</style></head>
          <body>
            <h1>Quarterly Update</h1>
            <p>Hello <strong>Team</strong>, check <a href="https://example.com/report">the report</a> and run <code>cargo test</code>.</p>
            <ul>
              <li>First item</li>
              <li>Second item</li>
            </ul>
            <img src="https://tracker.example.com/open?id=123" width="1" height="1" alt="" />
            <img src="https://cdn.example.com/spacer.gif" alt="" />
            <img src="https://cdn.example.com/bullet.png" width="16" height="16" alt="" />
            <img src="https://cdn.example.com/icon.png" alt="icon" />
            <img src="https://cdn.example.com/header-deco.png" />
            <img src="cid:inline-diagram@example.com" alt="" />
            <img src="https://cdn.example.com/chart.png" width="600" height="400" alt="Revenue Chart" />
          </body>
        </html>
        "#;

        let parsed = parse_message_body(Some(html), Some("Fallback plain"));
        assert!(matches!(
            parsed.blocks.first(),
            Some(ContentBlock::Heading { level: 1, .. })
        ));
        assert_eq!(parsed.links.len(), 1);
        assert_eq!(parsed.links[0].url, "https://example.com/report");
        assert_eq!(parsed.links[0].label, "the report");

        let images: Vec<_> = parsed
            .blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Image { alt, src } => Some((alt.as_str(), src.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            images,
            vec![
                ("", "cid:inline-diagram@example.com"),
                ("Revenue Chart", "https://cdn.example.com/chart.png"),
            ]
        );
    }

    #[test]
    fn layout_vs_data_table_heuristic() {
        let html = r#"
        <html><body>
          <table role="presentation">
            <tr><td><p>Wrapper header</p></td></tr>
          </table>
          <table>
            <tr><td><p>Single column layout</p></td></tr>
            <tr><td><p>Second block</p></td></tr>
          </table>
          <table>
            <thead>
              <tr><th>Service</th><th>Status</th><th>Latency</th></tr>
            </thead>
            <tbody>
              <tr><td>API</td><td>OK</td><td>12ms</td></tr>
              <tr><td>DB</td><td>OK</td><td>4ms</td></tr>
            </tbody>
          </table>
        </body></html>
        "#;

        let parsed = parse_html(html);
        let tables: Vec<&DataTable> = parsed
            .blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Table(t) => Some(t),
                _ => None,
            })
            .collect();

        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].headers, vec!["Service", "Status", "Latency"]);
        assert_eq!(tables[0].rows.len(), 2);

        let box_lines = tables[0].render_box_lines();
        assert!(box_lines[0].starts_with('┌'));
        assert!(box_lines.iter().any(|l| l.contains("Service")));
        assert!(box_lines.last().unwrap().starts_with('└'));
    }

    #[test]
    fn quote_folding_detects_gmail_quote_and_plain_replies() {
        let html = r#"
        <html><body>
          <p>Sounds good, let's ship it.</p>
          <div class="gmail_quote">
            <div>On Mon, Jan 5, 2026 at 10:00 AM Alice &lt;alice@example.com&gt; wrote:</div>
            <blockquote class="gmail_quote">Can we ship today?</blockquote>
          </div>
        </body></html>
        "#;

        let parsed = parse_html(html);
        assert!(parsed
            .blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::FoldableQuote { .. })));

        let plain =
            "Thanks!\n\nOn Tue, Jan 6, 2026, Bob wrote:\n> Did you review the PR?\n> Looks great.";
        let parsed_plain = parse_plain_text(plain);
        assert!(parsed_plain.blocks.iter().any(|b| matches!(
            b,
            ContentBlock::FoldableQuote {
                header: Some(h),
                lines,
                ..
            } if h.contains("Bob wrote:") && lines.len() == 2
        )));
    }

    #[test]
    fn font_size_zero_and_mso_hide_wrappers_do_not_drop_visible_children() {
        let html = r#"
        <html><body>
          <div style="font-size: 0px; mso-hide: all;">
            <table role="presentation" style="font-size:0px;">
              <tr>
                <td style="font-size: 14px;">
                  <h2>Weekly Digest</h2>
                  <p>Important newsletter content.</p>
                </td>
              </tr>
            </table>
          </div>
          <div style="display: none;">Hidden preheader</div>
        </body></html>
        "#;

        let parsed = parse_html(html);
        assert!(parsed.blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Heading { level: 2, spans } if spans_to_plain_text(spans).contains("Weekly Digest")
        )));
        assert!(parsed.blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Paragraph(spans) if spans_to_plain_text(spans).contains("Important newsletter content.")
        )));
        assert!(!parsed.blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Paragraph(spans) if spans_to_plain_text(spans).contains("Hidden preheader")
        )));
    }

    #[test]
    fn falls_back_to_plain_text_when_html_yields_no_blocks_and_preserves_html_links() {
        let html = r#"
        <html><body>
          <a href="https://example.com/promo"><img src="https://cdn.example.com/banner.png" alt="" /></a>
        </body></html>
        "#;
        let plain = "Plain text fallback content for image-only email.";

        let parsed = parse_message_body(Some(html), Some(plain));
        assert!(parsed.blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Paragraph(spans) if spans_to_plain_text(spans).contains("Plain text fallback content")
        )));
        assert!(parsed
            .links
            .iter()
            .any(|l| l.url == "https://example.com/promo"));
    }

    #[test]
    fn forwarded_quote_only_email_renders_inline_instead_of_blank() {
        let html = r#"
        <html><body>
          <div class="gmail_quote">
            <div>---------- Forwarded message ---------</div>
            <p>Here is the forwarded agenda for tomorrow.</p>
          </div>
        </body></html>
        "#;

        let parsed = parse_html(html);
        assert!(!parsed
            .blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::FoldableQuote { .. })));
        assert!(parsed.blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Paragraph(spans) if spans_to_plain_text(spans).contains("forwarded agenda")
        )));
    }

    #[test]
    fn unflow_rfc3676_handles_delsp_space_stuffing_quotes_and_signature() {
        // delsp = false: trailing space kept as word separator
        let flowed_no_delsp = "This is a \r\nflowed paragraph.\r\n >space-stuffed\r\n>Quoted \r\n>continued\r\n-- \r\nAlice\r\n";
        let out_no = unflow_rfc3676(flowed_no_delsp, false);
        assert_eq!(
            out_no,
            "This is a flowed paragraph.\n>space-stuffed\n> Quoted continued\n-- \nAlice"
        );

        // delsp = true: trailing space deleted before joining
        let flowed_delsp = "supercali \nfragilistic\n";
        assert_eq!(unflow_rfc3676(flowed_delsp, true), "supercalifragilistic");
    }

    #[test]
    fn highlight_code_line_classifies_tokens_losslessly() {
        let line = r#"pub fn count(items: Vec<String>) -> usize { println!("n={}", 42); // ok }"#;
        let tokens = highlight_code_line(line, Some("rust"));
        let reconstructed: String = tokens.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(reconstructed, line);

        assert!(tokens
            .iter()
            .any(|(s, k)| s == "pub" && *k == CodeTokenKind::Keyword));
        assert!(tokens
            .iter()
            .any(|(s, k)| s == "Vec" && *k == CodeTokenKind::Type));
        assert!(tokens
            .iter()
            .any(|(s, k)| s == "usize" && *k == CodeTokenKind::Type));
        assert!(tokens
            .iter()
            .any(|(s, k)| s == "println!" && *k == CodeTokenKind::Macro));
        assert!(tokens
            .iter()
            .any(|(s, k)| s == "\"n={}\"" && *k == CodeTokenKind::String));
        assert!(tokens
            .iter()
            .any(|(s, k)| s == "42" && *k == CodeTokenKind::Number));
        assert!(tokens
            .iter()
            .any(|(s, k)| s.starts_with("//") && *k == CodeTokenKind::Comment));

        let py = "def greet(name): # say hi";
        let py_tokens = highlight_code_line(py, Some("python"));
        assert!(py_tokens
            .iter()
            .any(|(s, k)| s == "def" && *k == CodeTokenKind::Keyword));
        assert!(py_tokens
            .iter()
            .any(|(s, k)| s == "# say hi" && *k == CodeTokenKind::Comment));
    }

    #[test]
    fn thread_matches_body_query_respects_quote_toggle_and_unhydrated_fallback() {
        use crate::gmail::{Header, Message, MessagePart, MessagePartBody, Thread};
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;

        let body_plain =
            "Fresh reply about deployment.\n\nOn Mon, Bob wrote:\n> SecretQuotedKeyword\n";
        let encoded = URL_SAFE_NO_PAD.encode(body_plain.as_bytes());
        let full_thread = Thread {
            id: "t1".to_string(),
            history_id: None,
            messages: vec![Message {
                id: "m1".to_string(),
                thread_id: "t1".to_string(),
                label_ids: Vec::new(),
                snippet: "Fresh reply".to_string(),
                history_id: None,
                internal_date: Some("1000".to_string()),
                payload: Some(MessagePart {
                    part_id: Some("0".to_string()),
                    mime_type: Some("text/plain".to_string()),
                    filename: None,
                    headers: vec![
                        Header {
                            name: "Subject".to_string(),
                            value: "Release Notes".to_string(),
                        },
                        Header {
                            name: "From".to_string(),
                            value: "Alice <alice@example.com>".to_string(),
                        },
                    ],
                    body: Some(MessagePartBody {
                        attachment_id: None,
                        size: body_plain.len() as u64,
                        data: Some(encoded),
                    }),
                    parts: Vec::new(),
                }),
                size_estimate: None,
            }],
        };

        assert!(thread_matches_body_query(&full_thread, "deployment", false));
        assert!(!thread_matches_body_query(
            &full_thread,
            "secretquotedkeyword",
            false
        ));
        assert!(thread_matches_body_query(
            &full_thread,
            "secretquotedkeyword",
            true
        ));

        // Unhydrated metadata-only thread falls back to headers/snippet cleanly
        let meta_thread = Thread {
            id: "t2".to_string(),
            history_id: None,
            messages: vec![Message {
                id: "m2".to_string(),
                thread_id: "t2".to_string(),
                label_ids: Vec::new(),
                snippet: "Invoice #9988 ready".to_string(),
                history_id: None,
                internal_date: Some("1000".to_string()),
                payload: Some(MessagePart {
                    part_id: None,
                    mime_type: Some("text/plain".to_string()),
                    filename: None,
                    headers: vec![Header {
                        name: "Subject".to_string(),
                        value: "Billing".to_string(),
                    }],
                    body: None,
                    parts: Vec::new(),
                }),
                size_estimate: None,
            }],
        };
        assert!(!meta_thread.has_full_bodies());
        assert!(thread_matches_body_query(&meta_thread, "9988", false));
        assert!(!thread_matches_body_query(
            &meta_thread,
            "nonexistent",
            true
        ));
    }

    #[test]
    fn split_gmail_quote_html_separates_main_body_and_quote() {
        let html = r#"<div dir="ltr">My draft reply</div><div class="gmail_quote"><blockquote class="gmail_quote">Earlier</blockquote></div>"#;
        let (main, quote) = split_gmail_quote_html(html);
        assert_eq!(main, r#"<div dir="ltr">My draft reply</div>"#);
        assert_eq!(
            quote.as_deref(),
            Some(
                r#"<div class="gmail_quote"><blockquote class="gmail_quote">Earlier</blockquote></div>"#
            )
        );

        let no_quote = "<p>Fresh email</p>";
        assert_eq!(
            split_gmail_quote_html(no_quote),
            (no_quote.to_string(), None)
        );
    }

    #[test]
    fn html_to_editable_markdown_preserves_formatting_lists_code_links_and_quotes() {
        let html = r#"
        <html><body>
          <h2>Status Update</h2>
          <p>Shipped <strong>v2</strong> with <em>fast</em> <code>sync</code> and <del>old</del> <a href="https://example.com">docs</a>.</p>
          <ul><li>First</li><li>Second</li></ul>
          <ol><li>Step A</li><li>Step B</li></ol>
          <pre><code>let x = 1;</code></pre>
          <blockquote>Quoted note</blockquote>
        </body></html>
        "#;

        let md = html_to_editable_markdown(html);
        assert!(md.contains("## Status Update"));
        assert!(md.contains("**v2**"));
        assert!(md.contains("*fast*"));
        assert!(md.contains("`sync`"));
        assert!(md.contains("~~old~~"));
        assert!(md.contains("[docs](https://example.com)"));
        assert!(md.contains("- First\n- Second"));
        assert!(md.contains("1. Step A\n2. Step B"));
        assert!(md.contains("```\nlet x = 1;\n```"));
        assert!(md.contains("> Quoted note"));
    }
}
