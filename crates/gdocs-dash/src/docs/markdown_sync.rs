//! External `$EDITOR` / Neovim Markdown round-trip export, parse, and Myers-diff `docs.batchUpdate`
//! sync for Google Docs tabs.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::docs::ast::{DocBlock, ParsedDocTab};
use crate::docs::diff_ot::{
    build_surgical_batch_requests, extract_editable_paragraphs, AtomicInlineElement,
    AtomicInlineKind, CharStyle, EditableParagraph, ATOMIC_SENTINEL,
};
use crate::docs::editor::normalize_link_url;

/// Result of exporting one [`ParsedDocTab`] to Markdown for `$EDITOR`.
#[derive(Debug, Clone)]
pub struct ExportedTabMarkdown {
    pub tab_idx: usize,
    pub tab_id: String,
    pub filename: String,
    pub markdown: String,
    /// Maps `block_idx` -> 1-based line number in `markdown` (for `+{cursor_line}` launch).
    pub block_line_starts: HashMap<usize, usize>,
    /// Atomic inline elements referenced via `⟦CHIP:N⟧` / `⟦FN:N⟧` / `⟦IMG:N⟧` tokens.
    pub atomic_registry: Vec<AtomicInlineKind>,
}

/// Resolve the user's external editor command: `$VISUAL` -> `$EDITOR` -> `nvim`.
pub fn resolve_external_editor() -> (String, Vec<String>) {
    let raw = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "nvim".to_string());
    let mut parts = raw.split_whitespace();
    let bin = parts.next().unwrap_or("nvim").to_string();
    let args: Vec<String> = parts.map(str::to_string).collect();
    (bin, args)
}

/// Sanitize a Google Docs tab title into a clean, safe `<TabTitle>.md` filename, deduplicating
/// against `used_names`.
pub fn sanitize_tab_filename(title: &str, idx: usize, used_names: &mut HashSet<String>) -> String {
    let mut base = String::new();
    let mut prev_sep = false;
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            base.push(ch);
            prev_sep = false;
        } else if (ch.is_whitespace() || ch == '/' || ch == ':') && !prev_sep && !base.is_empty() {
            base.push('_');
            prev_sep = true;
        }
    }
    let base = base.trim_matches('_').to_string();
    let stem = if base.is_empty() {
        format!("Tab_{}", idx + 1)
    } else {
        base.chars().take(48).collect()
    };

    let mut candidate = format!("{stem}.md");
    let mut suffix = 2usize;
    while !used_names.insert(candidate.to_ascii_lowercase()) {
        candidate = format!("{stem}_{suffix}.md");
        suffix += 1;
    }
    candidate
}

/// Export a [`ParsedDocTab`] to clean Markdown preserving headings, nested lists, quotes, code
/// blocks, GFM pipe tables, inline styles (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`,
/// `[label](url)`), and opaque Smart Chip / Footnote / InlineImage round-trip tokens.
pub fn export_tab_to_markdown(
    tab_idx: usize,
    tab: &ParsedDocTab,
    filename: String,
) -> ExportedTabMarkdown {
    let mut lines: Vec<String> = Vec::new();
    let mut block_line_starts: HashMap<usize, usize> = HashMap::new();
    let mut atomic_registry: Vec<AtomicInlineKind> = Vec::new();

    let mut in_code_fence = false;

    for (b_idx, block) in tab.blocks.iter().enumerate() {
        match block {
            DocBlock::Paragraph(p) => {
                let ep = EditableParagraph::from_ast(format!("p:{b_idx}"), p, None);
                if ep.is_code_block {
                    if !in_code_fence {
                        lines.push("```".to_string());
                        in_code_fence = true;
                    }
                    block_line_starts.insert(b_idx, lines.len() + 1);
                    lines.push(ep.text.replace(ATOMIC_SENTINEL, ""));
                    continue;
                } else if in_code_fence {
                    lines.push("```".to_string());
                    lines.push(String::new());
                    in_code_fence = false;
                }

                block_line_starts.insert(b_idx, lines.len() + 1);
                let inline = render_editable_inline_md(&ep, &mut atomic_registry);

                if let Some(lvl) = ep.heading_level {
                    let hashes = "#".repeat(usize::from(lvl.clamp(1, 6)));
                    lines.push(format!("{hashes} {inline}"));
                    lines.push(String::new());
                } else if let Some(ordered) = ep.bullet_ordered {
                    let indent = "  ".repeat(ep.bullet_nesting.min(8));
                    let marker = if ordered { "1. " } else { "- " };
                    lines.push(format!("{indent}{marker}{inline}"));
                } else if ep.is_quote {
                    lines.push(format!("> {inline}"));
                    lines.push(String::new());
                } else {
                    lines.push(inline);
                    lines.push(String::new());
                }
            }
            DocBlock::Table { rows, .. } => {
                if in_code_fence {
                    lines.push("```".to_string());
                    lines.push(String::new());
                    in_code_fence = false;
                }
                block_line_starts.insert(b_idx, lines.len() + 1);
                for (r_idx, row) in rows.iter().enumerate() {
                    let mut cells_md = Vec::with_capacity(row.len());
                    for (c_idx, cell) in row.iter().enumerate() {
                        let cell_parts: Vec<String> = cell
                            .paragraphs
                            .iter()
                            .enumerate()
                            .map(|(pi, cp)| {
                                let cep = EditableParagraph::from_ast(
                                    format!("t:{b_idx}:{r_idx}:{c_idx}:{pi}"),
                                    cp,
                                    None,
                                );
                                render_editable_inline_md(&cep, &mut atomic_registry)
                                    .replace('|', "\\|")
                            })
                            .collect();
                        cells_md.push(cell_parts.join(" "));
                    }
                    lines.push(format!("| {} |", cells_md.join(" | ")));
                    if r_idx == 0 {
                        let sep = vec!["---"; row.len().max(1)].join(" | ");
                        lines.push(format!("| {sep} |"));
                    }
                }
                lines.push(String::new());
            }
            DocBlock::HorizontalRule { .. } => {
                if in_code_fence {
                    lines.push("```".to_string());
                    lines.push(String::new());
                    in_code_fence = false;
                }
                block_line_starts.insert(b_idx, lines.len() + 1);
                lines.push("---".to_string());
                lines.push(String::new());
            }
            DocBlock::Image { image, .. } => {
                if in_code_fence {
                    lines.push("```".to_string());
                    lines.push(String::new());
                    in_code_fence = false;
                }
                block_line_starts.insert(b_idx, lines.len() + 1);
                let label = if !image.title.is_empty() {
                    image.title.clone()
                } else {
                    image.object_id.clone()
                };
                lines.push(format!("<!-- gdocs:image:{label} -->"));
                lines.push(String::new());
            }
        }
    }

    if in_code_fence {
        lines.push("```".to_string());
    }

    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let mut markdown = lines.join("\n");
    if !markdown.is_empty() {
        markdown.push('\n');
    }

    ExportedTabMarkdown {
        tab_idx,
        tab_id: tab.tab_id.clone(),
        filename,
        markdown,
        block_line_starts,
        atomic_registry,
    }
}

fn render_editable_inline_md(
    ep: &EditableParagraph,
    atomic_registry: &mut Vec<AtomicInlineKind>,
) -> String {
    let chars: Vec<char> = ep.text.chars().collect();
    let styles = ep.char_styles();
    let mut out = String::new();

    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == ATOMIC_SENTINEL {
            if let Some(a) = ep.atomic_at(i) {
                let id = atomic_registry.len();
                let tag = match &a.kind {
                    AtomicInlineKind::SmartChip(_) => "CHIP",
                    AtomicInlineKind::FootnoteRef(_) => "FN",
                    AtomicInlineKind::InlineImage(_) => "IMG",
                    AtomicInlineKind::SuggestedInsertion(_) => "SUGG",
                };
                atomic_registry.push(a.kind.clone());
                out.push_str(&format!("⟦{tag}:{id}⟧"));
            }
            i += 1;
            continue;
        }
        let st = &styles[i];
        let mut j = i + 1;
        while j < chars.len() && chars[j] != ATOMIC_SENTINEL && &styles[j] == st {
            j += 1;
        }
        let chunk: String = chars[i..j].iter().collect();
        out.push_str(&wrap_inline_md(&chunk, st));
        i = j;
    }
    out
}

fn wrap_inline_md(text: &str, st: &CharStyle) -> String {
    if text.is_empty() || st.is_plain() {
        return text.to_string();
    }
    // Preserve leading/trailing whitespace outside emphasis markers so Markdown stays valid
    let lead_len = text.len() - text.trim_start().len();
    let trail_len = text.len() - text.trim_end().len();
    if lead_len + trail_len >= text.len() {
        return text.to_string();
    }
    let lead = &text[..lead_len];
    let core = &text[lead_len..text.len() - trail_len];
    let trail = &text[text.len() - trail_len..];

    let mut inner = if st.code {
        format!("`{core}`")
    } else {
        core.to_string()
    };
    if st.strikethrough {
        inner = format!("~~{inner}~~");
    }
    if st.italic {
        inner = format!("*{inner}*");
    }
    if st.bold {
        inner = format!("**{inner}**");
    }
    if let Some(url) = &st.link_url {
        inner = format!("[{inner}]({url})");
    }
    format!("{lead}{inner}{trail}")
}

/// Parsed Markdown item: either a top-level paragraph or a table (rows of cells).
#[derive(Debug, Clone)]
enum ParsedMdItem {
    Paragraph(EditableParagraph),
    Table(Vec<Vec<EditableParagraph>>),
}

fn parse_markdown_items(md: &str, atomic_registry: &[AtomicInlineKind]) -> Vec<ParsedMdItem> {
    let raw_lines: Vec<&str> = md.lines().collect();
    let mut items = Vec::new();
    let mut i = 0usize;
    let mut next_id = 1usize;

    while i < raw_lines.len() {
        let line = raw_lines[i];
        let trimmed = line.trim();

        // Skip opaque HR / image placeholder comments (preserved untouched in Docs!)
        if trimmed.is_empty()
            || trimmed == "---"
            || (trimmed.starts_with("<!-- gdocs:image:") && trimmed.ends_with("-->"))
        {
            i += 1;
            continue;
        }

        // Fenced code block
        if trimmed.starts_with("```") {
            i += 1;
            while i < raw_lines.len() && !raw_lines[i].trim().starts_with("```") {
                let mut ep = EditableParagraph::new_empty(format!("md:{next_id}"), None);
                next_id += 1;
                ep.text = raw_lines[i].to_string();
                ep.is_code_block = true;
                items.push(ParsedMdItem::Paragraph(ep));
                i += 1;
            }
            if i < raw_lines.len() {
                i += 1; // consume closing ```
            }
            continue;
        }

        // GFM pipe table
        if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 2 {
            let mut rows = Vec::new();
            while i < raw_lines.len() {
                let tl = raw_lines[i].trim();
                if !(tl.starts_with('|') && tl.ends_with('|')) {
                    break;
                }
                let raw_cells = split_md_table_row(tl);
                // Skip GFM separator row `| --- | :---: |`
                let is_sep = !raw_cells.is_empty()
                    && raw_cells.iter().all(|c| {
                        let t = c.trim();
                        !t.is_empty() && t.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
                    });
                if !is_sep {
                    let row_paras: Vec<EditableParagraph> = raw_cells
                        .into_iter()
                        .map(|cell_md| {
                            let mut ep =
                                EditableParagraph::new_empty(format!("md:{next_id}"), None);
                            next_id += 1;
                            parse_inline_md_into(&cell_md, atomic_registry, &mut ep);
                            ep
                        })
                        .collect();
                    rows.push(row_paras);
                }
                i += 1;
            }
            if !rows.is_empty() {
                items.push(ParsedMdItem::Table(rows));
            }
            continue;
        }

        // Heading (`# `..`###### `)
        if let Some((lvl, rest)) = parse_heading_prefix(trimmed) {
            let mut ep = EditableParagraph::new_empty(format!("md:{next_id}"), None);
            next_id += 1;
            ep.heading_level = Some(lvl);
            parse_inline_md_into(rest, atomic_registry, &mut ep);
            items.push(ParsedMdItem::Paragraph(ep));
            i += 1;
            continue;
        }

        // Nested bullet or ordered list item
        if let Some((ordered, nesting, rest)) = parse_list_prefix(line) {
            let mut ep = EditableParagraph::new_empty(format!("md:{next_id}"), None);
            next_id += 1;
            ep.bullet_ordered = Some(ordered);
            ep.bullet_nesting = nesting;
            parse_inline_md_into(rest, atomic_registry, &mut ep);
            items.push(ParsedMdItem::Paragraph(ep));
            i += 1;
            continue;
        }

        // Blockquote (`> `)
        if let Some(rest) = trimmed
            .strip_prefix("> ")
            .or_else(|| trimmed.strip_prefix('>'))
        {
            let mut ep = EditableParagraph::new_empty(format!("md:{next_id}"), None);
            next_id += 1;
            ep.is_quote = true;
            parse_inline_md_into(rest.trim_start(), atomic_registry, &mut ep);
            items.push(ParsedMdItem::Paragraph(ep));
            i += 1;
            continue;
        }

        // Regular paragraph
        let mut ep = EditableParagraph::new_empty(format!("md:{next_id}"), None);
        next_id += 1;
        parse_inline_md_into(line, atomic_registry, &mut ep);
        items.push(ParsedMdItem::Paragraph(ep));
        i += 1;
    }

    items
}

fn split_md_table_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_heading_prefix(s: &str) -> Option<(u8, &str)> {
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && s.as_bytes().get(hashes) == Some(&b' ') {
        Some((hashes as u8, s[hashes + 1..].trim_start()))
    } else {
        None
    }
}

fn parse_list_prefix(line: &str) -> Option<(bool, usize, &str)> {
    let leading_spaces = line.chars().take_while(|&c| c == ' ').count();
    let nesting = (leading_spaces / 2).min(8);
    let rest = &line[leading_spaces..];
    if let Some(body) = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")) {
        return Some((false, nesting, body));
    }
    // Numbered list: `1. `, `2. `, etc.
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && rest.as_bytes().get(digits) == Some(&b'.')
        && rest.as_bytes().get(digits + 1) == Some(&b' ')
    {
        return Some((true, nesting, &rest[digits + 2..]));
    }
    None
}

/// Parse inline Markdown (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`, `[label](url)`) and
/// opaque round-trip tokens (`⟦CHIP:N⟧`, `⟦FN:N⟧`, `⟦IMG:N⟧`) into an [`EditableParagraph`].
fn parse_inline_md_into(
    src: &str,
    atomic_registry: &[AtomicInlineKind],
    ep: &mut EditableParagraph,
) {
    let mut styles: Vec<CharStyle> = Vec::new();
    parse_inline_recursive(
        src,
        &CharStyle::default(),
        atomic_registry,
        &mut ep.text,
        &mut styles,
        &mut ep.atomics,
    );
    ep.set_char_styles(&styles);
}

fn parse_inline_recursive(
    src: &str,
    cur_style: &CharStyle,
    atomic_registry: &[AtomicInlineKind],
    out_text: &mut String,
    out_styles: &mut Vec<CharStyle>,
    out_atomics: &mut Vec<AtomicInlineElement>,
) {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &src[i..];

        // 1. Atomic round-trip token: `⟦CHIP:N⟧` / `⟦FN:N⟧` / `⟦IMG:N⟧`
        if let Some(after_open) = rest.strip_prefix('⟦') {
            if let Some(close_rel) = after_open.find('⟧') {
                let token_body = &after_open[..close_rel];
                if let Some((_, id_str)) = token_body.split_once(':') {
                    if let Ok(id) = id_str.parse::<usize>() {
                        if let Some(kind) = atomic_registry.get(id) {
                            let char_pos = out_text.chars().count();
                            out_text.push(ATOMIC_SENTINEL);
                            out_styles.push(CharStyle::default());
                            out_atomics.push(AtomicInlineElement {
                                char_pos,
                                kind: kind.clone(),
                            });
                            i += '⟦'.len_utf8() + close_rel + '⟧'.len_utf8();
                            continue;
                        }
                    }
                }
            }
        }

        // 2. Link `[label](url)`
        if bytes[i] == b'[' {
            if let Some(close_b) = rest[1..].find("](") {
                let label = &rest[1..1 + close_b];
                let after_mid = &rest[1 + close_b + 2..];
                if let Some(close_p) = after_mid.find(')') {
                    let url = &after_mid[..close_p];
                    if !label.is_empty() && !url.is_empty() && !url.contains(' ') {
                        let mut st = cur_style.clone();
                        st.link_url = normalize_link_url(url);
                        parse_inline_recursive(
                            label,
                            &st,
                            atomic_registry,
                            out_text,
                            out_styles,
                            out_atomics,
                        );
                        i += 1 + close_b + 2 + close_p + 1;
                        continue;
                    }
                }
            }
        }

        // 2b. Bold + Italic `***...***` (must come BEFORE `**` and `*`!)
        if let Some(after_open) = rest.strip_prefix("***") {
            if let Some(end_rel) = after_open.find("***") {
                let inner = &after_open[..end_rel];
                if !inner.is_empty() {
                    let mut st = cur_style.clone();
                    st.bold = true;
                    st.italic = true;
                    parse_inline_recursive(
                        inner,
                        &st,
                        atomic_registry,
                        out_text,
                        out_styles,
                        out_atomics,
                    );
                    i += 3 + end_rel + 3;
                    continue;
                }
            }
        }

        // 3. Bold `**...**`
        if let Some(after_open) = rest.strip_prefix("**") {
            if let Some(end_rel) = after_open.find("**") {
                let inner = &after_open[..end_rel];
                if !inner.is_empty() {
                    let mut st = cur_style.clone();
                    st.bold = true;
                    parse_inline_recursive(
                        inner,
                        &st,
                        atomic_registry,
                        out_text,
                        out_styles,
                        out_atomics,
                    );
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }

        // 4. Strikethrough `~~...~~`
        if let Some(after_open) = rest.strip_prefix("~~") {
            if let Some(end_rel) = after_open.find("~~") {
                let inner = &after_open[..end_rel];
                if !inner.is_empty() {
                    let mut st = cur_style.clone();
                    st.strikethrough = true;
                    parse_inline_recursive(
                        inner,
                        &st,
                        atomic_registry,
                        out_text,
                        out_styles,
                        out_atomics,
                    );
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }

        // 5. Inline code `` `...` ``
        if bytes[i] == b'`' {
            if let Some(end_rel) = rest[1..].find('`') {
                let inner = &rest[1..1 + end_rel];
                if !inner.is_empty() {
                    let mut st = cur_style.clone();
                    st.code = true;
                    for ch in inner.chars() {
                        out_text.push(ch);
                        out_styles.push(st.clone());
                    }
                    i += 1 + end_rel + 1;
                    continue;
                }
            }
        }

        // 6. Italic `*...*`
        if bytes[i] == b'*' && !rest.starts_with("**") {
            if let Some(end_rel) = rest[1..].find('*') {
                let inner = &rest[1..1 + end_rel];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    let mut st = cur_style.clone();
                    st.italic = true;
                    parse_inline_recursive(
                        inner,
                        &st,
                        atomic_registry,
                        out_text,
                        out_styles,
                        out_atomics,
                    );
                    i += 1 + end_rel + 1;
                    continue;
                }
            }
        }

        // Literal character
        let ch = rest.chars().next().unwrap();
        out_text.push(ch);
        out_styles.push(cur_style.clone());
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------------------
// Myers O(ND) Diff & Minimal `docs.batchUpdate` Sync
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffStep {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Standard Myers shortest-edit-script diff over arbitrary `Eq` slices.
fn myers_diff<T: PartialEq>(a: &[T], b: &[T]) -> Vec<DiffStep> {
    let n = a.len();
    let m = b.len();
    let max = n + m;
    if max == 0 {
        return Vec::new();
    }
    let offset = max as isize;
    let mut v: Vec<isize> = vec![0; 2 * max + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    'outer: for d in 0..=(max as isize) {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let idx = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x as usize >= n && y as usize >= m {
                break 'outer;
            }
            k += 2;
        }
    }

    // Backtrack shortest edit script
    let mut steps = Vec::new();
    let mut x = n as isize;
    let mut y = m as isize;
    for (d_usize, prev_v) in trace.iter().enumerate().rev() {
        let d = d_usize as isize;
        let k = x - y;
        let idx = (k + offset) as usize;
        let prev_k = if k == -d || (k != d && prev_v[idx - 1] < prev_v[idx + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            steps.push(DiffStep::Equal(x as usize, y as usize));
        }
        if d > 0 {
            if x == prev_x {
                y -= 1;
                steps.push(DiffStep::Insert(y as usize));
            } else {
                x -= 1;
                steps.push(DiffStep::Delete(x as usize));
            }
        }
    }
    steps.reverse();
    steps
}

/// Align edited Markdown against `original_tab` via Myers diff, returning `(base_all, edited_all)`
/// so callers can either build surgical requests directly or perform a 3-way Patience rebase on conflict!
pub fn align_markdown_to_editable_paragraphs(
    original_tab: &ParsedDocTab,
    edited_md: &str,
    atomic_registry: &[AtomicInlineKind],
) -> (Vec<EditableParagraph>, Vec<EditableParagraph>) {
    let base_all = extract_editable_paragraphs(original_tab);
    let parsed_items = parse_markdown_items(edited_md, atomic_registry);

    // Split base paragraphs into top-level vs per-table cell paragraphs
    let base_top: Vec<EditableParagraph> = base_all
        .iter()
        .filter(|p| p.table_cell.is_none() && !p.text.is_empty())
        .cloned()
        .collect();
    let base_empty_top: Vec<EditableParagraph> = base_all
        .iter()
        .filter(|p| p.table_cell.is_none() && p.text.is_empty())
        .cloned()
        .collect();
    let mut base_tables: Vec<(usize, Vec<EditableParagraph>)> = Vec::new();
    for p in &base_all {
        if let Some((tb, _, _, _)) = p.table_cell {
            if let Some(entry) = base_tables.iter_mut().find(|(b, _)| *b == tb) {
                entry.1.push(p.clone());
            } else {
                base_tables.push((tb, vec![p.clone()]));
            }
        }
    }

    let mut md_top: Vec<EditableParagraph> = Vec::new();
    let mut md_tables: Vec<Vec<Vec<EditableParagraph>>> = Vec::new();
    for item in parsed_items {
        match item {
            ParsedMdItem::Paragraph(p) => md_top.push(p),
            ParsedMdItem::Table(rows) => md_tables.push(rows),
        }
    }

    // 1. Align top-level paragraphs via Myers diff over `(heading_level, bullet_ordered, text)`!
    let base_sigs: Vec<_> = base_top.iter().map(EditableParagraph::signature).collect();
    let md_sigs: Vec<_> = md_top.iter().map(EditableParagraph::signature).collect();
    let script = myers_diff(&base_sigs, &md_sigs);

    // Reconstruct aligned edited top-level list (pairing adjacent Delete+Insert runs as in-place edits!)
    let mut edited_all: Vec<EditableParagraph> = Vec::new();
    let mut idx = 0usize;
    while idx < script.len() {
        match script[idx] {
            DiffStep::Equal(bi, mi) => {
                // Keep exact base key & coordinates, adopting any inline format edits
                let mut merged = md_top[mi].clone();
                merged.key = base_top[bi].key.clone();
                merged.orig_start_index = base_top[bi].orig_start_index;
                merged.orig_end_index = base_top[bi].orig_end_index;
                edited_all.push(merged);
                idx += 1;
            }
            DiffStep::Delete(_) | DiffStep::Insert(_) => {
                let mut dels = Vec::new();
                let mut inss = Vec::new();
                while idx < script.len() {
                    match script[idx] {
                        DiffStep::Delete(bi) => {
                            dels.push(bi);
                            idx += 1;
                        }
                        DiffStep::Insert(mi) => {
                            inss.push(mi);
                            idx += 1;
                        }
                        DiffStep::Equal(_, _) => break,
                    }
                }
                let paired = dels.len().min(inss.len());
                for k in 0..paired {
                    let bi = dels[k];
                    let mi = inss[k];
                    let mut updated = md_top[mi].clone();
                    updated.key = base_top[bi].key.clone();
                    updated.orig_start_index = base_top[bi].orig_start_index;
                    updated.orig_end_index = base_top[bi].orig_end_index;
                    edited_all.push(updated);
                }
                for &mi in &inss[paired..] {
                    // Pure newly inserted paragraph
                    edited_all.push(md_top[mi].clone());
                }
                // Any leftover `dels[paired..]` are omitted -> cleanly deleted!
            }
        }
    }

    // Keep original empty spacer paragraphs untouched so exporting/saving doesn't wipe doc spacing
    edited_all.extend(base_empty_top);

    // 2. Align table cells in-place by `(table_idx, r, c)` without duplicating multi-paragraph cells!
    for (ti, (_tb, orig_cells)) in base_tables.iter().enumerate() {
        if let Some(md_rows) = md_tables.get(ti) {
            let mut by_rc: std::collections::BTreeMap<(usize, usize), Vec<&EditableParagraph>> =
                std::collections::BTreeMap::new();
            for cell in orig_cells {
                if let Some((_, _, r, c)) = cell.table_cell {
                    by_rc.entry((r, c)).or_default().push(cell);
                }
            }
            for ((r, c), cell_paras) in by_rc {
                if let Some(md_cell) = md_rows.get(r).and_then(|rw| rw.get(c)) {
                    if cell_paras.len() == 1 {
                        let mut updated = cell_paras[0].clone();
                        updated.text = md_cell.text.clone();
                        updated.formats = md_cell.formats.clone();
                        updated.atomics = md_cell.atomics.clone();
                        edited_all.push(updated);
                    } else {
                        let orig_joined = cell_paras
                            .iter()
                            .map(|p| p.text.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        if md_cell.text.trim() == orig_joined.trim() {
                            for p in cell_paras {
                                edited_all.push((*p).clone());
                            }
                        } else {
                            let mut first = cell_paras[0].clone();
                            first.text = md_cell.text.clone();
                            first.formats = md_cell.formats.clone();
                            first.atomics = md_cell.atomics.clone();
                            edited_all.push(first);
                            for trailing in &cell_paras[1..] {
                                let mut empty = (*trailing).clone();
                                empty.text.clear();
                                empty.formats.clear();
                                empty.atomics.clear();
                                edited_all.push(empty);
                            }
                        }
                    }
                } else {
                    for p in cell_paras {
                        edited_all.push((*p).clone());
                    }
                }
            }
        } else {
            // Preserve table untouched if omitted
            edited_all.extend(orig_cells.iter().cloned());
        }
    }

    (base_all, edited_all)
}

/// Diff edited Markdown against `original_tab` via Myers diff and emit minimal `docs.batchUpdate`
/// requests preserving untouched Smart Chips, headings, nested lists, inline styles, and table cells.
pub fn diff_markdown_to_batch_requests(
    original_tab: &ParsedDocTab,
    edited_md: &str,
    atomic_registry: &[AtomicInlineKind],
) -> Vec<Value> {
    let (base_all, edited_all) =
        align_markdown_to_editable_paragraphs(original_tab, edited_md, atomic_registry);
    build_surgical_batch_requests(&base_all, &edited_all, &[], Some(&original_tab.tab_id))
}

/// Convert initial Markdown entered in the Create Doc modal into rich formatted `docs.batchUpdate`
/// requests against a brand-new empty Google Doc (single empty paragraph at UTF-16 `[1, 2)`).
pub fn markdown_to_initial_doc_requests(markdown: &str) -> Vec<Value> {
    let trimmed = markdown.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let parsed_items = parse_markdown_items(trimmed, &[]);
    let md_top: Vec<EditableParagraph> = parsed_items
        .into_iter()
        .filter_map(|it| match it {
            ParsedMdItem::Paragraph(p) => Some(p),
            ParsedMdItem::Table(_) => None,
        })
        .collect();
    if md_top.is_empty() {
        return Vec::new();
    }
    let mut base_first = EditableParagraph::new_empty("p:0".to_string(), None);
    base_first.orig_start_index = Some(1);
    base_first.orig_end_index = Some(2);

    let mut edited = Vec::with_capacity(md_top.len());
    for (idx, mut p) in md_top.into_iter().enumerate() {
        if idx == 0 {
            p.key = "p:0".to_string();
            p.orig_start_index = Some(1);
            p.orig_end_index = Some(2);
        }
        edited.push(p);
    }
    build_surgical_batch_requests(&[base_first], &edited, &[], None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::ast::ParsedDocument;
    use crate::model::doc::GoogleDocument;

    fn sample_doc() -> ParsedDocument {
        let json = serde_json::json!({
            "documentId": "doc-md",
            "title": "RFC",
            "revisionId": "rev-1",
            "body": {
                "content": [
                    {
                        "startIndex": 1,
                        "endIndex": 12,
                        "paragraph": {
                            "paragraphStyle": { "namedStyleType": "HEADING_1" },
                            "elements": [{ "textRun": { "content": "Overview H\n" } }]
                        }
                    },
                    {
                        "startIndex": 12,
                        "endIndex": 27,
                        "paragraph": {
                            "elements": [
                                { "textRun": { "content": "Hi " } },
                                { "person": { "personProperties": { "name": "Maya", "email": "m@x.io" } } },
                                { "textRun": { "content": " world!\n" } }
                            ]
                        }
                    },
                    {
                        "startIndex": 27,
                        "endIndex": 42,
                        "paragraph": {
                            "elements": [{ "textRun": { "content": "Unchanged tail\n" } }]
                        }
                    }
                ]
            }
        });
        let raw: GoogleDocument = serde_json::from_value(json).unwrap();
        ParsedDocument::from_google_doc(&raw)
    }

    #[test]
    fn unchanged_markdown_round_trip_emits_zero_requests() {
        let doc = sample_doc();
        let tab = &doc.tabs[0];
        let exported = export_tab_to_markdown(0, tab, "Overview.md".into());
        assert!(exported.markdown.contains("# Overview H"));
        assert!(exported.markdown.contains("⟦CHIP:0⟧"));

        let reqs =
            diff_markdown_to_batch_requests(tab, &exported.markdown, &exported.atomic_registry);
        assert!(
            reqs.is_empty(),
            "Unchanged round-trip should emit 0 requests, got: {reqs:?}"
        );
    }

    #[test]
    fn markdown_edit_preserves_smart_chip_and_parses_inline_styles() {
        let doc = sample_doc();
        let tab = &doc.tabs[0];
        let exported = export_tab_to_markdown(0, tab, "Overview.md".into());
        let edited = exported
            .markdown
            .replace("world!", "**team** [docs](https://docs.google.com)");
        let reqs = diff_markdown_to_batch_requests(tab, &edited, &exported.atomic_registry);
        assert!(!reqs.is_empty());
        let joined = serde_json::to_string(&reqs).unwrap();
        // Should NOT touch "Overview H" or "Unchanged tail" or delete the chip at index 15!
        assert!(!joined.contains("Unchanged"));
        assert!(joined.contains("team"));
        assert!(joined.contains("https://docs.google.com"));
        assert!(joined.contains("\"bold\":true"));
    }

    #[test]
    fn sanitize_tab_filename_handles_special_chars_and_collisions() {
        let mut used = HashSet::new();
        assert_eq!(
            sanitize_tab_filename("Q2: Rollout / Plan!", 0, &mut used),
            "Q2_Rollout_Plan.md"
        );
        assert_eq!(
            sanitize_tab_filename("Q2: Rollout / Plan!", 1, &mut used),
            "Q2_Rollout_Plan_2.md"
        );
    }

    #[test]
    fn bold_italic_triple_asterisk_and_initial_markdown_requests() {
        let reqs = markdown_to_initial_doc_requests("# Title\n\n***Both*** and **Bold**");
        let s = serde_json::to_string(&reqs).unwrap();
        assert!(s.contains("HEADING_1"));
        assert!(s.contains("Both"));
        assert!(s.contains("\"bold\":true"));
        assert!(s.contains("\"italic\":true"));
    }
}
