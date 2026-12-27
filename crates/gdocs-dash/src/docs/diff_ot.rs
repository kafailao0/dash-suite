//! Surgical UTF-16 `docs.batchUpdate` diff generator and optimistic-concurrency rebase engine
//! for Google Docs API v1 Direct mode (`writeControl.targetRevisionId`).

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::docs::ast::{DocBlock, InlineSpan, ParagraphBlock, ParsedDocTab, ParsedDocument};

/// Count UTF-16 code units in a Rust UTF-8 string (Google Docs API v1 uses UTF-16 indices).
pub fn utf16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

/// Inline style span relative to a paragraph's plain text (character offsets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableFormatSpan {
    pub start_char: usize,
    pub end_char: usize,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link_url: Option<String>,
}

/// Normalized editable representation of a single paragraph (top-level or inside a table cell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableParagraph {
    /// Stable ID derived from original document position (`"p:<block>"` or `"t:<block>:<r>:<c>:<p>"`).
    pub key: String,
    pub text: String,
    pub heading_level: Option<u8>,
    pub bullet_ordered: Option<bool>,
    pub is_quote: bool,
    pub is_code_block: bool,
    pub formats: Vec<EditableFormatSpan>,
    /// Original UTF-16 start index in the Google Doc (`None` for newly inserted paragraphs).
    pub orig_start_index: Option<i64>,
    /// Original UTF-16 end index in the Google Doc (inclusive of trailing `\n`).
    pub orig_end_index: Option<i64>,
    /// If inside a table cell, records `(table_block_idx, table_start_index, row, col)`.
    pub table_cell: Option<(usize, i64, usize, usize)>,
}

impl EditableParagraph {
    pub fn from_ast(
        key: String,
        p: &ParagraphBlock,
        table_cell: Option<(usize, i64, usize, usize)>,
    ) -> Self {
        let mut text = String::new();
        let mut formats = Vec::new();
        for span in &p.spans {
            let start_char = text.chars().count();
            match span {
                InlineSpan::Text {
                    text: t,
                    bold,
                    italic,
                    code,
                    link_url,
                    ..
                } => {
                    text.push_str(t);
                    let end_char = text.chars().count();
                    if end_char > start_char && (*bold || *italic || *code || link_url.is_some()) {
                        formats.push(EditableFormatSpan {
                            start_char,
                            end_char,
                            bold: *bold,
                            italic: *italic,
                            code: *code,
                            link_url: link_url.clone(),
                        });
                    }
                }
                other => {
                    text.push_str(&other.plain_text(false));
                }
            }
        }
        Self {
            key,
            text,
            heading_level: p.heading_level,
            bullet_ordered: p.bullet.as_ref().map(|b| b.ordered),
            is_quote: p.is_quote,
            is_code_block: p.is_code_block,
            formats,
            orig_start_index: Some(p.start_index),
            orig_end_index: Some(p.end_index),
            table_cell,
        }
    }

    /// True if this paragraph contains opaque elements (Smart Chips / Footnotes) that should not
    /// be blindly rewritten unless the user explicitly edited the text.
    pub fn content_utf16_range(&self) -> Option<(i64, i64)> {
        let s = self.orig_start_index?;
        let e = self.orig_end_index?;
        // Every Docs paragraph ends with a mandatory '\n' at `e - 1`.
        let content_end = (e - 1).max(s);
        Some((s, content_end))
    }
}

/// Extract all editable paragraphs (top-level and table cells) from a [`ParsedDocTab`].
pub fn extract_editable_paragraphs(tab: &ParsedDocTab) -> Vec<EditableParagraph> {
    let mut out = Vec::new();
    for (b_idx, block) in tab.blocks.iter().enumerate() {
        match block {
            DocBlock::Paragraph(p) => {
                out.push(EditableParagraph::from_ast(format!("p:{b_idx}"), p, None));
            }
            DocBlock::Table {
                rows, start_index, ..
            } => {
                for (r_idx, row) in rows.iter().enumerate() {
                    for (c_idx, cell) in row.iter().enumerate() {
                        for (p_idx, para) in cell.paragraphs.iter().enumerate() {
                            out.push(EditableParagraph::from_ast(
                                format!("t:{b_idx}:{r_idx}:{c_idx}:{p_idx}"),
                                para,
                                Some((b_idx, *start_index, r_idx, c_idx)),
                            ));
                        }
                    }
                }
            }
            DocBlock::HorizontalRule { .. } | DocBlock::Image { .. } => {
                // Opaque blocks are preserved untouched by surgical diffing.
            }
        }
    }
    out
}

/// Structural table mutation queued during WYSIWYG editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableStructuralOp {
    InsertRowBelow {
        table_start_index: i64,
        row_index: usize,
        col_index: usize,
    },
    DeleteRow {
        table_start_index: i64,
        row_index: usize,
        col_index: usize,
    },
    InsertColRight {
        table_start_index: i64,
        row_index: usize,
        col_index: usize,
    },
    DeleteCol {
        table_start_index: i64,
        row_index: usize,
        col_index: usize,
    },
    MergeCells {
        table_start_index: i64,
        row_index: usize,
        col_index: usize,
        row_span: usize,
        col_span: usize,
    },
    UnmergeCells {
        table_start_index: i64,
        row_index: usize,
        col_index: usize,
        row_span: usize,
        col_span: usize,
    },
}

impl TableStructuralOp {
    pub fn to_batch_request(&self, tab_id: Option<&str>) -> Value {
        let loc = |idx: i64| -> Value {
            let mut m = json!({ "index": idx });
            if let Some(tid) = tab_id.filter(|s| !s.is_empty() && *s != "t.0") {
                m["tabId"] = json!(tid);
            }
            m
        };
        match *self {
            Self::InsertRowBelow {
                table_start_index,
                row_index,
                col_index,
            } => json!({
                "insertTableRow": {
                    "tableCellLocation": {
                        "tableStartLocation": loc(table_start_index),
                        "rowIndex": row_index,
                        "columnIndex": col_index,
                    },
                    "insertBelow": true,
                }
            }),
            Self::DeleteRow {
                table_start_index,
                row_index,
                col_index,
            } => json!({
                "deleteTableRow": {
                    "tableCellLocation": {
                        "tableStartLocation": loc(table_start_index),
                        "rowIndex": row_index,
                        "columnIndex": col_index,
                    }
                }
            }),
            Self::InsertColRight {
                table_start_index,
                row_index,
                col_index,
            } => json!({
                "insertTableColumn": {
                    "tableCellLocation": {
                        "tableStartLocation": loc(table_start_index),
                        "rowIndex": row_index,
                        "columnIndex": col_index,
                    },
                    "insertRight": true,
                }
            }),
            Self::DeleteCol {
                table_start_index,
                row_index,
                col_index,
            } => json!({
                "deleteTableColumn": {
                    "tableCellLocation": {
                        "tableStartLocation": loc(table_start_index),
                        "rowIndex": row_index,
                        "columnIndex": col_index,
                    }
                }
            }),
            Self::MergeCells {
                table_start_index,
                row_index,
                col_index,
                row_span,
                col_span,
            } => json!({
                "mergeTableCells": {
                    "tableRange": {
                        "tableCellLocation": {
                            "tableStartLocation": loc(table_start_index),
                            "rowIndex": row_index,
                            "columnIndex": col_index,
                        },
                        "rowSpan": row_span.max(1),
                        "columnSpan": col_span.max(1),
                    }
                }
            }),
            Self::UnmergeCells {
                table_start_index,
                row_index,
                col_index,
                row_span,
                col_span,
            } => json!({
                "unmergeTableCells": {
                    "tableRange": {
                        "tableCellLocation": {
                            "tableStartLocation": loc(table_start_index),
                            "rowIndex": row_index,
                            "columnIndex": col_index,
                        },
                        "rowSpan": row_span.max(1),
                        "columnSpan": col_span.max(1),
                    }
                }
            }),
        }
    }
}

/// Generate minimal, descending-UTF-16-index `docs.batchUpdate` requests between `base` and
/// `edited` paragraphs, leaving untouched paragraphs and opaque elements completely unmodified.
pub fn build_surgical_batch_requests(
    base: &[EditableParagraph],
    edited: &[EditableParagraph],
    table_ops: &[TableStructuralOp],
    tab_id: Option<&str>,
) -> Vec<Value> {
    let base_map: HashMap<&str, &EditableParagraph> =
        base.iter().map(|p| (p.key.as_str(), p)).collect();
    let edited_keys: HashMap<&str, &EditableParagraph> =
        edited.iter().map(|p| (p.key.as_str(), p)).collect();

    // Collect anchored operations keyed by descending UTF-16 anchor index so earlier edits
    // never shift the indices of subsequent operations in the same batch!
    let mut ops_by_index: Vec<(i64, Vec<Value>)> = Vec::new();

    // 1. Deleted base paragraphs (top-level only; table cells keep their mandatory newline)
    for bp in base {
        if !edited_keys.contains_key(bp.key.as_str()) && bp.table_cell.is_none() {
            if let (Some(s), Some(e)) = (bp.orig_start_index, bp.orig_end_index) {
                if e > s && s >= 1 {
                    ops_by_index.push((s, vec![delete_content_range_req(s, e, tab_id)]));
                }
            }
        }
    }

    // 2. Modified existing paragraphs
    for ep in edited {
        let Some(bp) = base_map.get(ep.key.as_str()) else {
            continue;
        };
        let Some((content_start, content_end)) = bp.content_utf16_range() else {
            continue;
        };
        if bp.text == ep.text
            && bp.heading_level == ep.heading_level
            && bp.bullet_ordered == ep.bullet_ordered
            && bp.formats == ep.formats
        {
            continue;
        }

        let mut reqs = Vec::new();

        // Minimal common-prefix / common-suffix diff inside this paragraph
        if bp.text != ep.text {
            let (del_start, del_end, ins_text) = compute_minimal_utf16_diff(&bp.text, &ep.text);
            let abs_del_start = content_start + del_start;
            let abs_del_end = (content_start + del_end).min(content_end);
            if abs_del_end > abs_del_start {
                reqs.push(delete_content_range_req(abs_del_start, abs_del_end, tab_id));
            }
            if !ins_text.is_empty() {
                reqs.push(insert_text_req(abs_del_start, &ins_text, tab_id));
            }
        }

        let new_para_end = content_start + utf16_len(&ep.text) + 1;

        // Heading style change
        if bp.heading_level != ep.heading_level {
            let named = match ep.heading_level {
                Some(1) => "HEADING_1",
                Some(2) => "HEADING_2",
                Some(3) => "HEADING_3",
                Some(4) => "HEADING_4",
                Some(5) => "HEADING_5",
                Some(6) => "HEADING_6",
                _ => "NORMAL_TEXT",
            };
            reqs.push(update_paragraph_style_req(
                content_start,
                new_para_end,
                named,
                tab_id,
            ));
        }

        // Bullet list change
        if bp.bullet_ordered != ep.bullet_ordered {
            match ep.bullet_ordered {
                Some(ordered) => {
                    let preset = if ordered {
                        "NUMBERED_DECIMAL_ALPHA_ROMAN"
                    } else {
                        "BULLET_DISC_CIRCLE_SQUARE"
                    };
                    reqs.push(create_bullets_req(
                        content_start,
                        new_para_end,
                        preset,
                        tab_id,
                    ));
                }
                None => {
                    reqs.push(delete_bullets_req(content_start, new_para_end, tab_id));
                }
            }
        }

        // Inline formatting spans (bold, italic, code, link)
        if bp.formats != ep.formats {
            for fmt in &ep.formats {
                let s_off = char_offset_to_utf16(&ep.text, fmt.start_char);
                let e_off = char_offset_to_utf16(&ep.text, fmt.end_char);
                if e_off > s_off {
                    reqs.push(update_text_style_req(
                        content_start + s_off,
                        content_start + e_off,
                        fmt,
                        tab_id,
                    ));
                }
            }
        }

        if !reqs.is_empty() {
            ops_by_index.push((content_start, reqs));
        }
    }

    // 3. Newly inserted paragraphs (insert right after their preceding anchored paragraph)
    let mut last_anchor_end = base
        .last()
        .and_then(|p| p.orig_end_index)
        .unwrap_or(1)
        .max(1);
    for (idx, ep) in edited.iter().enumerate() {
        if base_map.contains_key(ep.key.as_str()) {
            if let Some(e) = ep.orig_end_index {
                last_anchor_end = e;
            }
            continue;
        }
        // Find nearest preceding paragraph with an orig_end_index
        let insert_at = edited[..idx]
            .iter()
            .rev()
            .find_map(|p| p.orig_end_index)
            .unwrap_or(last_anchor_end)
            .max(1);
        let text_with_nl = format!("{}\n", ep.text);
        let mut reqs = vec![insert_text_req(insert_at, &text_with_nl, tab_id)];
        if let Some(lvl) = ep.heading_level {
            let named = format!("HEADING_{}", lvl.clamp(1, 6));
            reqs.push(update_paragraph_style_req(
                insert_at,
                insert_at + utf16_len(&text_with_nl),
                &named,
                tab_id,
            ));
        }
        ops_by_index.push((insert_at, reqs));
    }

    // Sort descending by index so earlier UTF-16 ranges are unaffected by later edits
    ops_by_index.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut flat: Vec<Value> = ops_by_index.into_iter().flat_map(|(_, r)| r).collect();

    // Append explicit table structural ops at the end
    for op in table_ops {
        flat.push(op.to_batch_request(tab_id));
    }

    flat
}

/// Compute `(del_start_utf16, del_end_utf16, insert_text)` using common prefix & suffix trimming.
pub fn compute_minimal_utf16_diff(old: &str, new: &str) -> (i64, i64, String) {
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();

    let mut prefix = 0usize;
    while prefix < old_chars.len()
        && prefix < new_chars.len()
        && old_chars[prefix] == new_chars[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < old_chars.len() - prefix
        && suffix < new_chars.len() - prefix
        && old_chars[old_chars.len() - 1 - suffix] == new_chars[new_chars.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let del_start_utf16: i64 = old_chars[..prefix]
        .iter()
        .map(|c| c.len_utf16() as i64)
        .sum();
    let del_len_utf16: i64 = old_chars[prefix..old_chars.len() - suffix]
        .iter()
        .map(|c| c.len_utf16() as i64)
        .sum();
    let insert_text: String = new_chars[prefix..new_chars.len() - suffix].iter().collect();

    (
        del_start_utf16,
        del_start_utf16 + del_len_utf16,
        insert_text,
    )
}

fn char_offset_to_utf16(text: &str, char_idx: usize) -> i64 {
    text.chars()
        .take(char_idx)
        .map(|c| c.len_utf16() as i64)
        .sum()
}

/// Result of attempting to rebase local edits against a newer remote revision after a
/// `writeControl.targetRevisionId` conflict.
#[derive(Debug, Clone)]
pub enum RebaseOutcome {
    /// No local edits overlapped with remote changes; ready to retry with rebased requests.
    CleanRebase {
        rebased_requests: Vec<Value>,
        new_revision_id: Option<String>,
    },
    /// At least one locally modified paragraph was also modified remotely.
    Conflict {
        conflicting_snippets: Vec<String>,
        new_revision_id: Option<String>,
    },
}

/// Attempt to rebase local edits `(base -> local)` onto a freshly fetched `remote_doc`.
pub fn rebase_edits_against_remote(
    base: &[EditableParagraph],
    local: &[EditableParagraph],
    table_ops: &[TableStructuralOp],
    remote_doc: &ParsedDocument,
    tab_idx: usize,
) -> RebaseOutcome {
    let Some(remote_tab) = remote_doc.tabs.get(tab_idx) else {
        return RebaseOutcome::Conflict {
            conflicting_snippets: vec!["Active tab was removed remotely".to_string()],
            new_revision_id: remote_doc.revision_id.clone(),
        };
    };
    let remote = extract_editable_paragraphs(remote_tab);

    // Match each base paragraph to remote by exact text (or same key) to detect non-overlapping edits
    let mut base_to_remote: HashMap<&str, &EditableParagraph> = HashMap::new();
    for bp in base {
        if let Some(rp) = remote
            .iter()
            .find(|r| r.key == bp.key && r.text == bp.text)
            .or_else(|| {
                remote
                    .iter()
                    .find(|r| r.text == bp.text && !bp.text.is_empty())
            })
        {
            base_to_remote.insert(bp.key.as_str(), rp);
        }
    }

    let base_map: HashMap<&str, &EditableParagraph> =
        base.iter().map(|p| (p.key.as_str(), p)).collect();

    let mut conflicting_snippets = Vec::new();
    let mut rebased_local = Vec::new();

    for lp in local {
        let Some(bp) = base_map.get(lp.key.as_str()) else {
            // Newly inserted local paragraph: keep it
            rebased_local.push(lp.clone());
            continue;
        };
        let modified_locally = bp.text != lp.text
            || bp.heading_level != lp.heading_level
            || bp.bullet_ordered != lp.bullet_ordered
            || bp.formats != lp.formats;

        if let Some(rp) = base_to_remote.get(lp.key.as_str()) {
            // Unchanged remotely -> update UTF-16 anchor indices to remote's coordinates!
            let mut updated = lp.clone();
            updated.key = rp.key.clone();
            updated.orig_start_index = rp.orig_start_index;
            updated.orig_end_index = rp.orig_end_index;
            rebased_local.push(updated);
        } else if modified_locally {
            // Paragraph changed both locally and remotely -> genuine overlapping conflict
            let preview: String = lp.text.chars().take(60).collect();
            conflicting_snippets.push(if preview.is_empty() {
                "(modified paragraph)".to_string()
            } else {
                preview
            });
        }
    }

    if !conflicting_snippets.is_empty() {
        return RebaseOutcome::Conflict {
            conflicting_snippets,
            new_revision_id: remote_doc.revision_id.clone(),
        };
    }

    let rebased_requests =
        build_surgical_batch_requests(&remote, &rebased_local, table_ops, Some(&remote_tab.tab_id));
    RebaseOutcome::CleanRebase {
        rebased_requests,
        new_revision_id: remote_doc.revision_id.clone(),
    }
}

// ---------------------------------------------------------------------------
// Google Docs API v1 JSON Request Builders
// ---------------------------------------------------------------------------

fn range_json(start: i64, end: i64, tab_id: Option<&str>) -> Value {
    let mut r = json!({ "startIndex": start, "endIndex": end });
    if let Some(tid) = tab_id.filter(|s| !s.is_empty() && *s != "t.0") {
        r["tabId"] = json!(tid);
    }
    r
}

fn location_json(index: i64, tab_id: Option<&str>) -> Value {
    let mut l = json!({ "index": index });
    if let Some(tid) = tab_id.filter(|s| !s.is_empty() && *s != "t.0") {
        l["tabId"] = json!(tid);
    }
    l
}

fn delete_content_range_req(start: i64, end: i64, tab_id: Option<&str>) -> Value {
    json!({
        "deleteContentRange": {
            "range": range_json(start, end, tab_id)
        }
    })
}

fn insert_text_req(index: i64, text: &str, tab_id: Option<&str>) -> Value {
    json!({
        "insertText": {
            "location": location_json(index, tab_id),
            "text": text
        }
    })
}

fn update_paragraph_style_req(
    start: i64,
    end: i64,
    named_style: &str,
    tab_id: Option<&str>,
) -> Value {
    json!({
        "updateParagraphStyle": {
            "range": range_json(start, end, tab_id),
            "paragraphStyle": {
                "namedStyleType": named_style
            },
            "fields": "namedStyleType"
        }
    })
}

fn create_bullets_req(start: i64, end: i64, preset: &str, tab_id: Option<&str>) -> Value {
    json!({
        "createParagraphBullets": {
            "range": range_json(start, end, tab_id),
            "bulletPreset": preset
        }
    })
}

fn delete_bullets_req(start: i64, end: i64, tab_id: Option<&str>) -> Value {
    json!({
        "deleteParagraphBullets": {
            "range": range_json(start, end, tab_id)
        }
    })
}

fn update_text_style_req(
    start: i64,
    end: i64,
    fmt: &EditableFormatSpan,
    tab_id: Option<&str>,
) -> Value {
    let mut style = serde_json::Map::new();
    let mut fields = Vec::new();
    if fmt.bold {
        style.insert("bold".into(), json!(true));
        fields.push("bold");
    }
    if fmt.italic {
        style.insert("italic".into(), json!(true));
        fields.push("italic");
    }
    if fmt.code {
        style.insert(
            "weightedFontFamily".into(),
            json!({ "fontFamily": "Roboto Mono" }),
        );
        fields.push("weightedFontFamily");
    }
    if let Some(url) = &fmt.link_url {
        style.insert("link".into(), json!({ "url": url }));
        fields.push("link");
    }
    json!({
        "updateTextStyle": {
            "range": range_json(start, end, tab_id),
            "textStyle": Value::Object(style),
            "fields": fields.join(",")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::doc::GoogleDocument;

    #[test]
    fn minimal_utf16_diff_handles_emoji_surrogate_pairs() {
        // "🚀" is 2 UTF-16 code units!
        let (ds, de, ins) = compute_minimal_utf16_diff("🚀 launch v1", "🚀 launch v2");
        // "🚀 launch v" = 2 + 9 = 11 UTF-16 code units
        assert_eq!(ds, 11);
        assert_eq!(de, 12);
        assert_eq!(ins, "2");
    }

    #[test]
    fn surgical_diff_only_touches_modified_paragraphs_in_descending_order() {
        let base = vec![
            EditableParagraph {
                key: "p:0".into(),
                text: "Heading".into(),
                heading_level: Some(1),
                bullet_ordered: None,
                is_quote: false,
                is_code_block: false,
                formats: vec![],
                orig_start_index: Some(1),
                orig_end_index: Some(9),
                table_cell: None,
            },
            EditableParagraph {
                key: "p:1".into(),
                text: "Untouched paragraph".into(),
                heading_level: None,
                bullet_ordered: None,
                is_quote: false,
                is_code_block: false,
                formats: vec![],
                orig_start_index: Some(9),
                orig_end_index: Some(29),
                table_cell: None,
            },
            EditableParagraph {
                key: "p:2".into(),
                text: "Target Q2".into(),
                heading_level: None,
                bullet_ordered: None,
                is_quote: false,
                is_code_block: false,
                formats: vec![],
                orig_start_index: Some(29),
                orig_end_index: Some(39),
                table_cell: None,
            },
        ];
        let mut edited = base.clone();
        edited[0].text = "Heading Updated".into();
        edited[2].text = "Target Q3".into();

        let reqs = build_surgical_batch_requests(&base, &edited, &[], None);
        // Should touch p:2 (around index 37) BEFORE p:0 (around index 8), never p:1!
        assert!(reqs.len() >= 3);
        let first_idx = reqs[0]["deleteContentRange"]["range"]["startIndex"]
            .as_i64()
            .unwrap();
        assert_eq!(first_idx, 37);
        assert!(reqs.iter().all(|r| !r.to_string().contains("Untouched")));
    }

    #[test]
    fn non_overlapping_rebase_succeeds_and_overlapping_detects_conflict() {
        let remote_json = r#"{
          "documentId": "doc1",
          "title": "RFC",
          "revisionId": "rev-2",
          "body": {
            "content": [
              { "startIndex": 1, "endIndex": 20, "paragraph": { "elements": [{ "textRun": { "content": "Remote header edit\n" } }] } },
              { "startIndex": 20, "endIndex": 32, "paragraph": { "elements": [{ "textRun": { "content": "Second line\n" } }] } }
            ]
          }
        }"#;
        let remote_raw: GoogleDocument = serde_json::from_str(remote_json).unwrap();
        let remote_parsed = ParsedDocument::from_google_doc(&remote_raw);

        let base = vec![
            EditableParagraph {
                key: "p:0".into(),
                text: "Original header".into(),
                heading_level: None,
                bullet_ordered: None,
                is_quote: false,
                is_code_block: false,
                formats: vec![],
                orig_start_index: Some(1),
                orig_end_index: Some(17),
                table_cell: None,
            },
            EditableParagraph {
                key: "p:1".into(),
                text: "Second line".into(),
                heading_level: None,
                bullet_ordered: None,
                is_quote: false,
                is_code_block: false,
                formats: vec![],
                orig_start_index: Some(17),
                orig_end_index: Some(29),
                table_cell: None,
            },
        ];

        // Case 1: Local edits p:1 only (non-overlapping with remote edit on p:0!)
        let mut local_clean = base.clone();
        local_clean[1].text = "Second line edited".into();
        match rebase_edits_against_remote(&base, &local_clean, &[], &remote_parsed, 0) {
            RebaseOutcome::CleanRebase {
                rebased_requests,
                new_revision_id,
            } => {
                assert_eq!(new_revision_id.as_deref(), Some("rev-2"));
                // Rebased index should start at 20 + 11 = 31 (remote's shifted index!)
                assert_eq!(rebased_requests[0]["insertText"]["location"]["index"], 31);
            }
            RebaseOutcome::Conflict { .. } => panic!("expected clean rebase"),
        }

        // Case 2: Local also edits p:0 (overlapping!)
        let mut local_conflict = base.clone();
        local_conflict[0].text = "Local header edit".into();
        assert!(matches!(
            rebase_edits_against_remote(&base, &local_conflict, &[], &remote_parsed, 0),
            RebaseOutcome::Conflict { .. }
        ));
    }
}
