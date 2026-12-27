//! Surgical UTF-16 `docs.batchUpdate` diff generator and optimistic-concurrency Patience rebase
//! engine for Google Docs API v1 Direct mode (`writeControl.targetRevisionId`).

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::docs::ast::{
    DocBlock, InlineImageAst, InlineSpan, ListBullet, ParagraphBlock, ParsedDocTab, ParsedDocument,
    SmartChipKind, SuggestionKind,
};

/// Object Replacement Character (`U+FFFC`): occupies **exactly 1 Rust `char` and 1 UTF-16 code
/// unit**, matching Google Docs API v1's 1-UTF-16-unit span for Smart Chips, Footnote References,
/// and Inline Images.
pub const ATOMIC_SENTINEL: char = '\u{FFFC}';

/// Count UTF-16 code units in a Rust UTF-8 string (Google Docs API v1 uses UTF-16 indices).
pub fn utf16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

/// Atomic inline element stored alongside an [`EditableParagraph`].
#[derive(Debug, Clone, PartialEq)]
pub enum AtomicInlineKind {
    SmartChip(SmartChipKind),
    FootnoteRef(String),
    InlineImage(InlineImageAst),
    /// Read-only inline suggested insertion (`SUGGESTIONS_INLINE`) preserved with exact UTF-16
    /// length so edits after a suggestion never drift in server UTF-16 coordinates!
    SuggestedInsertion(String),
}

impl AtomicInlineKind {
    pub fn display_label(&self) -> String {
        match self {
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
            Self::SuggestedInsertion(t) => t.clone(),
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::SmartChip(_) => "chip",
            Self::FootnoteRef(_) => "footnote",
            Self::InlineImage(_) => "image",
            Self::SuggestedInsertion(_) => "suggested edit",
        }
    }

    pub fn utf16_len(&self) -> i64 {
        match self {
            Self::SmartChip(_) | Self::FootnoteRef(_) | Self::InlineImage(_) => 1,
            Self::SuggestedInsertion(t) => utf16_len(t),
        }
    }

    pub fn to_inline_span(&self) -> InlineSpan {
        match self {
            Self::SmartChip(k) => InlineSpan::SmartChip(k.clone()),
            Self::FootnoteRef(n) => InlineSpan::FootnoteRef(n.clone()),
            Self::InlineImage(i) => InlineSpan::InlineImage(i.clone()),
            Self::SuggestedInsertion(t) => InlineSpan::Text {
                text: t.clone(),
                bold: false,
                italic: false,
                underline: false,
                strikethrough: false,
                code: false,
                link_url: None,
                fg_color: None,
                suggestion: SuggestionKind::Insertion,
            },
        }
    }
}

/// Position of an atomic inline element inside `EditableParagraph::text` (char offset of its
/// `ATOMIC_SENTINEL`).
#[derive(Debug, Clone, PartialEq)]
pub struct AtomicInlineElement {
    pub char_pos: usize,
    pub kind: AtomicInlineKind,
}

/// Effective inline style for a single character position.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CharStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link_url: Option<String>,
}

impl CharStyle {
    pub fn is_plain(&self) -> bool {
        !self.bold && !self.italic && !self.strikethrough && !self.code && self.link_url.is_none()
    }
}

/// Inline style span relative to a paragraph's plain text (character offsets `[start_char..end_char)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableFormatSpan {
    pub start_char: usize,
    pub end_char: usize,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link_url: Option<String>,
}

impl EditableFormatSpan {
    pub fn is_plain(&self) -> bool {
        !self.bold && !self.italic && !self.strikethrough && !self.code && self.link_url.is_none()
    }
}

/// Context describing whether an insertion touches a hyperlink boundary where Google Docs API v1
/// would otherwise bleed the adjacent link onto newly inserted text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkBoundaryContext {
    pub after_link_end: bool,
    pub at_start_before_link: bool,
}

impl LinkBoundaryContext {
    pub fn needs_link_clear(self) -> bool {
        self.after_link_end || self.at_start_before_link
    }
}

/// Detect whether inserting at `prefix_char` in `base_styles` sits at a hyperlink boundary.
pub fn detect_link_boundary(base_styles: &[CharStyle], prefix_char: usize) -> LinkBoundaryContext {
    let after_link_end = prefix_char > 0
        && base_styles
            .get(prefix_char - 1)
            .is_some_and(|s| s.link_url.is_some());
    let at_start_before_link =
        prefix_char == 0 && base_styles.first().is_some_and(|s| s.link_url.is_some());
    LinkBoundaryContext {
        after_link_end,
        at_start_before_link,
    }
}

/// Normalized editable representation of a single paragraph (top-level or inside a table cell).
#[derive(Debug, Clone, PartialEq)]
pub struct EditableParagraph {
    /// Stable ID derived from original document position (`"p:<block>"` or `"t:<block>:<r>:<c>:<p>"`).
    pub key: String,
    /// Paragraph text where Smart Chips, Footnote Refs, and Inline Images are represented by
    /// `ATOMIC_SENTINEL` (`'\u{FFFC}'`, 1 char = 1 UTF-16 code unit).
    pub text: String,
    pub heading_level: Option<u8>,
    pub bullet_ordered: Option<bool>,
    pub bullet_nesting: usize,
    pub is_quote: bool,
    pub is_code_block: bool,
    pub formats: Vec<EditableFormatSpan>,
    pub atomics: Vec<AtomicInlineElement>,
    /// Original UTF-16 start index in the Google Doc (`None` for newly inserted paragraphs).
    pub orig_start_index: Option<i64>,
    /// Original UTF-16 end index in the Google Doc (inclusive of trailing `\n`).
    pub orig_end_index: Option<i64>,
    /// If inside a table cell, records `(table_block_idx, table_start_index, row, col)`.
    pub table_cell: Option<(usize, i64, usize, usize)>,
}

impl EditableParagraph {
    pub fn new_empty(key: String, table_cell: Option<(usize, i64, usize, usize)>) -> Self {
        Self {
            key,
            text: String::new(),
            heading_level: None,
            bullet_ordered: None,
            bullet_nesting: 0,
            is_quote: false,
            is_code_block: false,
            formats: Vec::new(),
            atomics: Vec::new(),
            orig_start_index: None,
            orig_end_index: None,
            table_cell,
        }
    }

    pub fn from_ast(
        key: String,
        p: &ParagraphBlock,
        table_cell: Option<(usize, i64, usize, usize)>,
    ) -> Self {
        let mut text = String::new();
        let mut formats = Vec::new();
        let mut atomics = Vec::new();
        for span in &p.spans {
            let start_char = text.chars().count();
            match span {
                InlineSpan::Text {
                    text: t,
                    bold,
                    italic,
                    strikethrough,
                    code,
                    link_url,
                    suggestion,
                    ..
                } => {
                    // In Direct mode, `documents.get?suggestionsViewMode=SUGGESTIONS_INLINE`
                    // includes suggested insertions in the server UTF-16 index space — preserve
                    // them as read-only atomic sentinels with their exact UTF-16 length!
                    if *suggestion == SuggestionKind::Insertion {
                        if !t.is_empty() {
                            text.push(ATOMIC_SENTINEL);
                            atomics.push(AtomicInlineElement {
                                char_pos: start_char,
                                kind: AtomicInlineKind::SuggestedInsertion(t.clone()),
                            });
                        }
                        continue;
                    }
                    text.push_str(t);
                    let end_char = text.chars().count();
                    if end_char > start_char
                        && (*bold || *italic || *strikethrough || *code || link_url.is_some())
                    {
                        formats.push(EditableFormatSpan {
                            start_char,
                            end_char,
                            bold: *bold,
                            italic: *italic,
                            strikethrough: *strikethrough,
                            code: *code,
                            link_url: link_url.clone(),
                        });
                    }
                }
                InlineSpan::SmartChip(kind) => {
                    text.push(ATOMIC_SENTINEL);
                    atomics.push(AtomicInlineElement {
                        char_pos: start_char,
                        kind: AtomicInlineKind::SmartChip(kind.clone()),
                    });
                }
                InlineSpan::FootnoteRef(num) => {
                    text.push(ATOMIC_SENTINEL);
                    atomics.push(AtomicInlineElement {
                        char_pos: start_char,
                        kind: AtomicInlineKind::FootnoteRef(num.clone()),
                    });
                }
                InlineSpan::InlineImage(img) => {
                    text.push(ATOMIC_SENTINEL);
                    atomics.push(AtomicInlineElement {
                        char_pos: start_char,
                        kind: AtomicInlineKind::InlineImage(img.clone()),
                    });
                }
            }
        }
        Self {
            key,
            text,
            heading_level: p.heading_level,
            bullet_ordered: p.bullet.as_ref().map(|b| b.ordered),
            bullet_nesting: p.bullet.as_ref().map(|b| b.nesting_level).unwrap_or(0),
            is_quote: p.is_quote,
            is_code_block: p.is_code_block,
            formats,
            atomics,
            orig_start_index: Some(p.start_index),
            orig_end_index: Some(p.end_index),
            table_cell,
        }
    }

    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn atomic_at(&self, char_pos: usize) -> Option<&AtomicInlineElement> {
        self.atomics.iter().find(|a| a.char_pos == char_pos)
    }

    /// Exact server UTF-16 length of a single character index in `self.text` (accounting for
    /// multi-UTF-16 `SuggestedInsertion` atomic sentinels as well as 1-UTF-16 chips/images!).
    pub fn char_utf16_len(&self, char_idx: usize, ch: char) -> i64 {
        if ch == ATOMIC_SENTINEL {
            self.atomic_at(char_idx)
                .map(|a| a.kind.utf16_len())
                .unwrap_or(1)
        } else {
            ch.len_utf16() as i64
        }
    }

    /// Exact server UTF-16 length of `self.text` (excluding trailing mandatory `\n`).
    pub fn total_utf16_len(&self) -> i64 {
        self.text
            .chars()
            .enumerate()
            .map(|(i, ch)| self.char_utf16_len(i, ch))
            .sum()
    }

    /// Per-character UTF-16 offset table of length `char_len + 1`.
    pub fn utf16_offsets(&self) -> Vec<i64> {
        let mut out = Vec::with_capacity(self.text.chars().count() + 1);
        let mut acc = 0i64;
        for (i, ch) in self.text.chars().enumerate() {
            out.push(acc);
            acc += self.char_utf16_len(i, ch);
        }
        out.push(acc);
        out
    }

    /// Shift all inline format spans and atomic positions when inserting `delta` chars at `at_char`.
    pub fn shift_spans_on_insert(&mut self, at_char: usize, delta: usize) {
        if delta == 0 {
            return;
        }
        for fmt in &mut self.formats {
            if fmt.start_char >= at_char {
                fmt.start_char += delta;
                fmt.end_char += delta;
            } else if fmt.end_char > at_char {
                // Inserting strictly inside a formatted span extends it cleanly
                fmt.end_char += delta;
            }
        }
        for a in &mut self.atomics {
            if a.char_pos >= at_char {
                a.char_pos += delta;
            }
        }
    }

    /// Trim and shift all inline format spans and atomic positions when deleting `[start..end)`.
    pub fn shift_spans_on_delete(&mut self, start_char: usize, end_char: usize) {
        if end_char <= start_char {
            return;
        }
        let delta = end_char - start_char;
        self.formats.retain_mut(|fmt| {
            if fmt.end_char <= start_char {
                true
            } else if fmt.start_char >= end_char {
                fmt.start_char -= delta;
                fmt.end_char -= delta;
                true
            } else {
                // Overlaps deletion range
                let new_start = fmt.start_char.min(start_char);
                let new_end = if fmt.end_char > end_char {
                    fmt.end_char - delta
                } else {
                    start_char
                };
                fmt.start_char = new_start;
                fmt.end_char = new_end;
                fmt.end_char > fmt.start_char
            }
        });
        self.atomics.retain_mut(|a| {
            if a.char_pos < start_char {
                true
            } else if a.char_pos >= end_char {
                a.char_pos -= delta;
                true
            } else {
                false
            }
        });
    }

    /// Compute the effective per-character style vector for every character in `self.text`.
    pub fn char_styles(&self) -> Vec<CharStyle> {
        let len = self.char_len();
        let mut styles = vec![CharStyle::default(); len];
        for fmt in &self.formats {
            let s = fmt.start_char.min(len);
            let e = fmt.end_char.min(len);
            for st in &mut styles[s..e] {
                if fmt.bold {
                    st.bold = true;
                }
                if fmt.italic {
                    st.italic = true;
                }
                if fmt.strikethrough {
                    st.strikethrough = true;
                }
                if fmt.code {
                    st.code = true;
                }
                if let Some(u) = &fmt.link_url {
                    st.link_url = Some(u.clone());
                }
            }
        }
        styles
    }

    /// Rebuild normalized, non-overlapping `self.formats` from a per-character style vector.
    pub fn set_char_styles(&mut self, styles: &[CharStyle]) {
        self.formats = compress_char_styles(styles);
    }

    /// Style at a single character offset.
    pub fn style_at(&self, char_idx: usize) -> CharStyle {
        let mut st = CharStyle::default();
        for fmt in &self.formats {
            if char_idx >= fmt.start_char && char_idx < fmt.end_char {
                if fmt.bold {
                    st.bold = true;
                }
                if fmt.italic {
                    st.italic = true;
                }
                if fmt.strikethrough {
                    st.strikethrough = true;
                }
                if fmt.code {
                    st.code = true;
                }
                if let Some(u) = &fmt.link_url {
                    st.link_url = Some(u.clone());
                }
            }
        }
        st
    }

    /// Human-readable plain text expanding atomic sentinels to their display labels (for search/yank).
    pub fn display_plain_text(&self) -> String {
        let mut out = String::with_capacity(self.text.len());
        for (ci, ch) in self.text.chars().enumerate() {
            if ch == ATOMIC_SENTINEL {
                if let Some(a) = self.atomic_at(ci) {
                    out.push_str(&a.kind.display_label());
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    /// Convert this edited paragraph back into an AST [`ParagraphBlock`] for live In-Place WYSIWYG
    /// rendering via `render_doc_tab_with_options`.
    pub fn to_ast_paragraph(&self, fallback_bullet: Option<&ListBullet>) -> ParagraphBlock {
        let chars: Vec<char> = self.text.chars().collect();
        let styles = self.char_styles();
        let mut spans: Vec<InlineSpan> = Vec::new();

        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == ATOMIC_SENTINEL {
                if let Some(a) = self.atomic_at(i) {
                    spans.push(a.kind.to_inline_span());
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
            spans.push(InlineSpan::Text {
                text: chunk,
                bold: st.bold,
                italic: st.italic,
                underline: st.link_url.is_some(),
                strikethrough: st.strikethrough,
                code: st.code || self.is_code_block,
                link_url: st.link_url.clone(),
                fg_color: None,
                suggestion: SuggestionKind::None,
            });
            i = j;
        }

        let bullet = self.bullet_ordered.map(|ordered| {
            let marker = if let Some(fb) = fallback_bullet {
                if fb.ordered == ordered && fb.nesting_level == self.bullet_nesting {
                    fb.marker.clone()
                } else if ordered {
                    "1.".to_string()
                } else {
                    match self.bullet_nesting % 3 {
                        0 => "•".to_string(),
                        1 => "◦".to_string(),
                        _ => "▪".to_string(),
                    }
                }
            } else if ordered {
                "1.".to_string()
            } else {
                match self.bullet_nesting % 3 {
                    0 => "•".to_string(),
                    1 => "◦".to_string(),
                    _ => "▪".to_string(),
                }
            };
            ListBullet {
                list_id: fallback_bullet
                    .map(|fb| fb.list_id.clone())
                    .unwrap_or_else(|| "live-list".to_string()),
                nesting_level: self.bullet_nesting,
                ordered,
                is_checkbox: fallback_bullet.is_some_and(|fb| fb.is_checkbox),
                checked: fallback_bullet.is_some_and(|fb| fb.checked),
                marker,
            }
        });

        ParagraphBlock {
            spans,
            heading_level: self.heading_level,
            is_subtitle: false,
            heading_id: None,
            bullet,
            is_quote: self.is_quote,
            is_code_block: self.is_code_block,
            start_index: self.orig_start_index.unwrap_or(0),
            end_index: self.orig_end_index.unwrap_or(0),
        }
    }

    /// Original UTF-16 content range excluding the mandatory trailing `\n`.
    pub fn content_utf16_range(&self) -> Option<(i64, i64)> {
        let s = self.orig_start_index?;
        let e = self.orig_end_index?;
        let content_end = (e - 1).max(s);
        Some((s, content_end))
    }

    /// Signature used by Patience unique-anchor alignment in rebase: `(heading_level, bullet_ordered, text)`.
    pub fn signature(&self) -> (Option<u8>, Option<bool>, String) {
        (self.heading_level, self.bullet_ordered, self.text.clone())
    }

    /// True when two paragraphs have identical editable content & formatting (ignoring coordinates/key).
    pub fn content_eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.heading_level == other.heading_level
            && self.bullet_ordered == other.bullet_ordered
            && self.bullet_nesting == other.bullet_nesting
            && self.is_quote == other.is_quote
            && self.is_code_block == other.is_code_block
            && (self.formats == other.formats || self.char_styles() == other.char_styles())
    }
}

/// Compress a per-character [`CharStyle`] slice into minimal non-overlapping [`EditableFormatSpan`]s.
pub fn compress_char_styles(styles: &[CharStyle]) -> Vec<EditableFormatSpan> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < styles.len() {
        if styles[i].is_plain() {
            i += 1;
            continue;
        }
        let st = &styles[i];
        let mut j = i + 1;
        while j < styles.len() && &styles[j] == st {
            j += 1;
        }
        out.push(EditableFormatSpan {
            start_char: i,
            end_char: j,
            bold: st.bold,
            italic: st.italic,
            strikethrough: st.strikethrough,
            code: st.code,
            link_url: st.link_url.clone(),
        });
        i = j;
    }
    out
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
    InsertRowAbove {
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
    InsertColLeft {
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
    InsertTable {
        index: i64,
        rows: usize,
        cols: usize,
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
            Self::InsertRowAbove {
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
                    "insertBelow": false,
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
            Self::InsertColLeft {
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
                    "insertRight": false,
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
            Self::InsertTable { index, rows, cols } => json!({
                "insertTable": {
                    "rows": rows.clamp(1, 20),
                    "columns": cols.clamp(1, 20),
                    "location": loc(index.max(1)),
                }
            }),
        }
    }
}

/// Segment an intra-paragraph text diff around preserved `ATOMIC_SENTINEL` (`\u{FFFC}`) elements
/// so editing both before and after a SmartChip/Footnote/Image/Suggestion in the same flush NEVER
/// deletes or clobbers the atomic element, while computing exact server UTF-16 indices!
fn emit_atomic_safe_text_diff(
    content_start: i64,
    content_end: i64,
    bp: &EditableParagraph,
    ep: &EditableParagraph,
    bp_styles: &[CharStyle],
    tab_id: Option<&str>,
    reqs: &mut Vec<Value>,
) -> Vec<CharStyle> {
    let bp_chars: Vec<char> = bp.text.chars().collect();
    let ep_chars: Vec<char> = ep.text.chars().collect();
    let bp_offsets = bp.utf16_offsets();

    // Match preserved atomic sentinels sequentially by `(kind)` so untouched atomics stay anchored!
    let bp_atom_positions: Vec<(usize, &AtomicInlineKind)> = bp_chars
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c == ATOMIC_SENTINEL)
        .filter_map(|(i, _)| bp.atomic_at(i).map(|a| (i, &a.kind)))
        .collect();
    let ep_atom_positions: Vec<(usize, &AtomicInlineKind)> = ep_chars
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c == ATOMIC_SENTINEL)
        .filter_map(|(i, _)| ep.atomic_at(i).map(|a| (i, &a.kind)))
        .collect();

    // Greedily pair matching atomic kinds in order (strictly increasing indices on both sides)
    let mut matched_pairs: Vec<(usize, usize)> = Vec::new();
    let mut e_cursor = 0usize;
    for &(bi, bk) in &bp_atom_positions {
        if let Some(rel) = ep_atom_positions[e_cursor..]
            .iter()
            .position(|&(_, ek)| ek == bk)
        {
            let ei = ep_atom_positions[e_cursor + rel].0;
            matched_pairs.push((bi, ei));
            e_cursor += rel + 1;
        }
    }

    // Build `(bp_seg_start..bp_seg_end, ep_seg_start..ep_seg_end)` segments between matched atomics
    let mut segs: Vec<((usize, usize), (usize, usize))> =
        Vec::with_capacity(matched_pairs.len() + 1);
    let mut prev_b = 0usize;
    let mut prev_e = 0usize;
    for &(bi, ei) in &matched_pairs {
        segs.push(((prev_b, bi), (prev_e, ei)));
        prev_b = bi + 1;
        prev_e = ei + 1;
    }
    segs.push(((prev_b, bp_chars.len()), (prev_e, ep_chars.len())));

    // Compute per-segment edits (collect descending by UTF-16 offset so earlier segments don't shift later ones!)
    let mut seg_ops: Vec<(i64, Vec<Value>)> = Vec::new();
    let mut inherited: Vec<CharStyle> = vec![CharStyle::default(); ep_chars.len()];

    for (seg_idx, &((bs, be), (es, ee))) in segs.iter().enumerate() {
        let b_slice: String = bp_chars[bs..be].iter().collect();
        let e_slice: String = ep_chars[es..ee].iter().collect();
        let b_seg_styles = &bp_styles[bs.min(bp_styles.len())..be.min(bp_styles.len())];

        if b_slice == e_slice {
            for k in 0..(ee - es) {
                inherited[es + k] = b_seg_styles.get(k).cloned().unwrap_or_default();
            }
        } else {
            let (prefix, suffix, _, _, raw_ins) =
                compute_minimal_utf16_diff_detailed(&b_slice, &e_slice);
            let del_b_char_start = bs + prefix;
            let del_b_char_end = be.saturating_sub(suffix);
            let abs_del_start = content_start + bp_offsets[del_b_char_start];
            let abs_del_end = (content_start + bp_offsets[del_b_char_end]).min(content_end);
            let ins_text: String = raw_ins.chars().filter(|&c| c != ATOMIC_SENTINEL).collect();

            let mut op_reqs = Vec::new();
            if abs_del_end > abs_del_start {
                op_reqs.push(delete_content_range_req(abs_del_start, abs_del_end, tab_id));
            }
            if !ins_text.is_empty() {
                op_reqs.push(insert_text_req(abs_del_start, &ins_text, tab_id));
            }
            if !op_reqs.is_empty() {
                seg_ops.push((abs_del_start, op_reqs));
            }

            // Compute inherited styles for this segment, wiring `detect_link_boundary` so typing
            // right after a link end or at col 0 before a link ALWAYS triggers explicit link clear!
            let abs_prefix = bs + prefix;
            let boundary = detect_link_boundary(bp_styles, abs_prefix);
            let mut inherited_on_ins = if abs_prefix > 0 {
                bp_styles.get(abs_prefix - 1).cloned().unwrap_or_default()
            } else {
                bp_styles.first().cloned().unwrap_or_default()
            };
            if boundary.needs_link_clear() && inherited_on_ins.link_url.is_none() {
                // Force emit_style_diff_requests to emit explicit `fields: "link"` clear on plain runs
                inherited_on_ins.link_url = Some("__boundary_link__".to_string());
            }

            let seg_e_len = ee - es;
            let ins_char_len = seg_e_len.saturating_sub(prefix + suffix);
            for k in 0..prefix {
                inherited[es + k] = b_seg_styles.get(k).cloned().unwrap_or_default();
            }
            for k in 0..ins_char_len {
                inherited[es + prefix + k] = inherited_on_ins.clone();
            }
            let b_seg_len = b_seg_styles.len();
            for k in 0..suffix {
                inherited[es + prefix + ins_char_len + k] = b_seg_styles
                    .get(b_seg_len.saturating_sub(suffix) + k)
                    .cloned()
                    .unwrap_or_default();
            }
        }

        // Preserve neutral style on matched atomic sentinel itself
        if let Some(&(_, ei)) = matched_pairs.get(seg_idx) {
            inherited[ei] = CharStyle::default();
        }
    }

    seg_ops.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, r) in seg_ops {
        reqs.extend(r);
    }

    inherited
}

/// Shift a `TableStructuralOp`'s anchor index by `delta` UTF-16 code units.
fn shift_table_op(op: &TableStructuralOp, delta: i64) -> TableStructuralOp {
    if delta == 0 {
        return op.clone();
    }
    match op {
        TableStructuralOp::InsertRowBelow {
            table_start_index,
            row_index,
            col_index,
        } => TableStructuralOp::InsertRowBelow {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
        },
        TableStructuralOp::InsertRowAbove {
            table_start_index,
            row_index,
            col_index,
        } => TableStructuralOp::InsertRowAbove {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
        },
        TableStructuralOp::DeleteRow {
            table_start_index,
            row_index,
            col_index,
        } => TableStructuralOp::DeleteRow {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
        },
        TableStructuralOp::InsertColRight {
            table_start_index,
            row_index,
            col_index,
        } => TableStructuralOp::InsertColRight {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
        },
        TableStructuralOp::InsertColLeft {
            table_start_index,
            row_index,
            col_index,
        } => TableStructuralOp::InsertColLeft {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
        },
        TableStructuralOp::DeleteCol {
            table_start_index,
            row_index,
            col_index,
        } => TableStructuralOp::DeleteCol {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
        },
        TableStructuralOp::MergeCells {
            table_start_index,
            row_index,
            col_index,
            row_span,
            col_span,
        } => TableStructuralOp::MergeCells {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
            row_span: *row_span,
            col_span: *col_span,
        },
        TableStructuralOp::UnmergeCells {
            table_start_index,
            row_index,
            col_index,
            row_span,
            col_span,
        } => TableStructuralOp::UnmergeCells {
            table_start_index: (*table_start_index + delta).max(1),
            row_index: *row_index,
            col_index: *col_index,
            row_span: *row_span,
            col_span: *col_span,
        },
        TableStructuralOp::InsertTable { index, rows, cols } => TableStructuralOp::InsertTable {
            index: (*index + delta).max(1),
            rows: *rows,
            cols: *cols,
        },
    }
}

fn table_op_anchor(op: &TableStructuralOp) -> i64 {
    match op {
        TableStructuralOp::InsertRowBelow {
            table_start_index, ..
        }
        | TableStructuralOp::InsertRowAbove {
            table_start_index, ..
        }
        | TableStructuralOp::DeleteRow {
            table_start_index, ..
        }
        | TableStructuralOp::InsertColRight {
            table_start_index, ..
        }
        | TableStructuralOp::InsertColLeft {
            table_start_index, ..
        }
        | TableStructuralOp::DeleteCol {
            table_start_index, ..
        }
        | TableStructuralOp::MergeCells {
            table_start_index, ..
        }
        | TableStructuralOp::UnmergeCells {
            table_start_index, ..
        } => *table_start_index,
        TableStructuralOp::InsertTable { index, .. } => *index,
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
    let edited_keys: HashSet<&str> = edited.iter().map(|p| p.key.as_str()).collect();

    // Segment end index for top-level body (Google Docs rejects `insertText` at `>= segment_end_index`!)
    let top_segment_end = base
        .iter()
        .filter(|p| p.table_cell.is_none())
        .filter_map(|p| p.orig_end_index)
        .max()
        .unwrap_or(1);
    let first_top_start = base
        .iter()
        .filter(|p| p.table_cell.is_none())
        .filter_map(|p| p.orig_start_index)
        .min()
        .unwrap_or(1)
        .max(1);

    // Track per-cell segment end index so `Enter`/`o`/`O` inside a table cell inserts strictly `< cell_end`!
    let mut cell_segment_ends: HashMap<(usize, usize, usize), i64> = HashMap::new();
    for bp in base {
        if let Some((tb, _, r, c)) = bp.table_cell {
            if let Some(e) = bp.orig_end_index {
                let entry = cell_segment_ends.entry((tb, r, c)).or_insert(e);
                *entry = (*entry).max(e);
            }
        }
    }

    // Track UTF-16 delta events `(anchor_index, is_insertion, delta)` so trailing `table_ops`
    // shift cleanly when text edits precede a table in the same batch!
    let mut delta_events: Vec<(i64, bool, i64)> = Vec::new();

    // Collect anchored operations keyed by `(descending_anchor_index, priority)`:
    // priority 1 = existing-paragraph edit/delete at `anchor_index`
    // priority 0 = newly inserted paragraph BEFORE `anchor_index`
    // Sorting descending by `(anchor_index, priority)` executes priority 1 BEFORE priority 0 at
    // the same index so inserting a paragraph before `X` NEVER shifts an edit/delete at `X`!
    let mut ops_by_index: Vec<(i64, u8, Vec<Value>)> = Vec::new();

    // 1. Deleted base paragraphs (top-level only; table cells keep their mandatory newline)
    for bp in base {
        if !edited_keys.contains(bp.key.as_str()) && bp.table_cell.is_none() {
            if let (Some(s), Some(e)) = (bp.orig_start_index, bp.orig_end_index) {
                if e > s && s >= 1 {
                    ops_by_index.push((s, 1, vec![delete_content_range_req(s, e, tab_id)]));
                    delta_events.push((s, false, -(e - s)));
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
        if bp.content_eq(ep) {
            continue;
        }

        let mut reqs = Vec::new();
        let bp_styles = bp.char_styles();
        let ep_styles = ep.char_styles();

        // Track inherited style for every char in `ep.text` right after atomic-safe text diff!
        let mut inherited_styles: Vec<CharStyle> = if bp.text == ep.text {
            bp_styles.clone()
        } else {
            emit_atomic_safe_text_diff(
                content_start,
                content_end,
                bp,
                ep,
                &bp_styles,
                tab_id,
                &mut reqs,
            )
        };

        let clean_ep_utf16 = ep.total_utf16_len();
        let bp_utf16 = bp.total_utf16_len();
        if clean_ep_utf16 != bp_utf16 {
            delta_events.push((content_start, false, clean_ep_utf16 - bp_utf16));
        }
        let new_para_end = content_start + clean_ep_utf16 + 1;

        // Heading style change
        if bp.heading_level != ep.heading_level {
            reqs.push(update_paragraph_style_req(
                content_start,
                new_para_end,
                named_style_for_heading(ep.heading_level),
                tab_id,
            ));
        }

        // Quote style change
        if bp.is_quote != ep.is_quote {
            reqs.push(update_quote_style_req(
                content_start,
                new_para_end,
                ep.is_quote,
                tab_id,
            ));
        }

        // Code block style change
        if bp.is_code_block != ep.is_code_block && clean_ep_utf16 > 0 {
            reqs.push(update_inline_code_style_req(
                content_start,
                content_start + clean_ep_utf16,
                ep.is_code_block,
                tab_id,
            ));
            for st in &mut inherited_styles {
                st.code = ep.is_code_block;
            }
        }

        // Bullet list & nesting change
        if bp.bullet_ordered != ep.bullet_ordered || bp.bullet_nesting != ep.bullet_nesting {
            if bp.bullet_ordered.is_some() {
                reqs.push(delete_bullets_req(content_start, new_para_end, tab_id));
                reqs.push(clear_bullet_indent_req(content_start, new_para_end, tab_id));
            }
            if let Some(ordered) = ep.bullet_ordered {
                let tabs = "\t".repeat(ep.bullet_nesting.min(8));
                let extra = tabs.len() as i64;
                if !tabs.is_empty() {
                    reqs.push(insert_text_req(content_start, &tabs, tab_id));
                }
                let preset = if ordered {
                    "NUMBERED_DECIMAL_ALPHA_ROMAN"
                } else {
                    "BULLET_DISC_CIRCLE_SQUARE"
                };
                reqs.push(create_bullets_req(
                    content_start,
                    new_para_end + extra,
                    preset,
                    tab_id,
                ));
            }
        }

        // Inline formatting diff (code FIRST, then bold/italic/strikethrough/link, explicit clears!)
        if inherited_styles != ep_styles {
            let ep_offsets = ep.utf16_offsets();
            emit_style_diff_requests_with_offsets(
                content_start,
                &ep_offsets,
                &inherited_styles,
                &ep_styles,
                tab_id,
                &mut reqs,
            );
        }

        if !reqs.is_empty() {
            ops_by_index.push((content_start, 1, reqs));
        }
    }

    // 3. Newly inserted paragraphs (both top-level AND table-cell paragraphs!)
    //    Keyed by `(insert_at, is_at_segment_end)` so multi-paragraph groups keep exact order!
    let mut insertions_by_anchor: HashMap<(i64, bool), Vec<&EditableParagraph>> = HashMap::new();
    for (idx, ep) in edited.iter().enumerate() {
        if base_map.contains_key(ep.key.as_str()) {
            continue;
        }
        if let Some((tb, _, r, c)) = ep.table_cell {
            // Table-cell paragraph insertion (`Enter`/`o`/`O` inside a table cell!)
            let cell_end = cell_segment_ends.get(&(tb, r, c)).copied().unwrap_or(1);
            let prev_in_cell = edited[..idx]
                .iter()
                .rev()
                .find(|p| {
                    p.table_cell
                        .is_some_and(|(b, _, rr, cc)| b == tb && rr == r && cc == c)
                })
                .and_then(|p| p.orig_end_index);
            let next_in_cell = edited[idx + 1..]
                .iter()
                .find(|p| {
                    p.table_cell
                        .is_some_and(|(b, _, rr, cc)| b == tb && rr == r && cc == c)
                })
                .and_then(|p| p.orig_start_index);
            let (insert_at, at_end) = if let Some(prev_e) = prev_in_cell {
                (prev_e.max(1), prev_e >= cell_end)
            } else if let Some(next_s) = next_in_cell {
                (next_s.max(1), false)
            } else {
                continue;
            };
            insertions_by_anchor
                .entry((insert_at, at_end))
                .or_default()
                .push(ep);
        } else {
            // Top-level paragraph insertion:
            // - If there's a preceding top-level base paragraph, insert after its `orig_end_index`
            // - Otherwise (inserting BEFORE paragraph 0, e.g. `O` on line 1!), insert at `first_top_start`!
            let prev_top_end = edited[..idx]
                .iter()
                .rev()
                .filter(|p| p.table_cell.is_none())
                .find_map(|p| p.orig_end_index);
            let (insert_at, at_end) = match prev_top_end {
                Some(pe) => (pe.max(1), pe >= top_segment_end),
                None => (first_top_start, false),
            };
            insertions_by_anchor
                .entry((insert_at, at_end))
                .or_default()
                .push(ep);
        }
    }

    for ((insert_at, at_end), group) in insertions_by_anchor {
        // Check boundary style of the paragraph right before/at `insert_at` so links & inline
        // styles NEVER bleed onto newly inserted plain runs!
        let boundary_style = base
            .iter()
            .find(|bp| {
                bp.orig_end_index == Some(insert_at) || bp.orig_start_index == Some(insert_at)
            })
            .map(|bp| {
                let st = bp.char_styles();
                if bp.orig_end_index == Some(insert_at) {
                    st.last().cloned().unwrap_or_default()
                } else {
                    st.first().cloned().unwrap_or_default()
                }
            })
            .unwrap_or_default();

        let mut reqs = Vec::new();
        let mut running_offset = 0i64;
        for ep in group {
            let clean_text: String = ep.text.chars().filter(|&c| c != ATOMIC_SENTINEL).collect();
            let p_start = insert_at + running_offset;
            let text_utf16 = utf16_len(&clean_text);

            // When appending at the very end of a body/cell segment (`at_end == true`), insert
            // `"\n"` at `p_start - 1` (strictly `< segment_end_index` to avoid HTTP 400!) and then
            // insert the new paragraph text at `p_start`!
            if at_end {
                let split_idx = (p_start - 1).max(1);
                reqs.push(insert_text_req(split_idx, "\n", tab_id));
                if !clean_text.is_empty() {
                    reqs.push(insert_text_req(p_start, &clean_text, tab_id));
                }
            } else {
                // Keep '\n' split separate from text insertion + link-clearing to prevent link bleed!
                reqs.push(insert_text_req(p_start, "\n", tab_id));
                if !clean_text.is_empty() {
                    reqs.push(insert_text_req(p_start, &clean_text, tab_id));
                }
            }
            let p_end = p_start + text_utf16 + 1;

            // Heading / normal style
            reqs.push(update_paragraph_style_req(
                p_start,
                p_end,
                named_style_for_heading(ep.heading_level),
                tab_id,
            ));

            // Quote style
            if ep.is_quote {
                reqs.push(update_quote_style_req(p_start, p_end, true, tab_id));
            }

            // Code block style
            if ep.is_code_block && text_utf16 > 0 {
                reqs.push(update_inline_code_style_req(
                    p_start,
                    p_start + text_utf16,
                    true,
                    tab_id,
                ));
            }

            // Explicitly clear any link/bold/italic/strikethrough/code inherited from the adjacent
            // paragraph at `insert_at`, and apply target formats cleanly!
            let target_styles: Vec<CharStyle> = ep
                .text
                .chars()
                .zip(ep.char_styles())
                .filter_map(|(ch, st)| (ch != ATOMIC_SENTINEL).then_some(st))
                .collect();
            if !clean_text.is_empty() {
                let mut inherited_base = boundary_style.clone();
                if ep.is_code_block {
                    inherited_base.code = true;
                }
                let inherited_vec = vec![inherited_base; target_styles.len()];
                emit_style_diff_requests(
                    p_start,
                    &clean_text,
                    &inherited_vec,
                    &target_styles,
                    tab_id,
                    &mut reqs,
                );
            }

            // Bullet list (+ nesting tabs)
            if let Some(ordered) = ep.bullet_ordered {
                let tabs = "\t".repeat(ep.bullet_nesting.min(8));
                let extra = tabs.len() as i64;
                if !tabs.is_empty() {
                    reqs.push(insert_text_req(p_start, &tabs, tab_id));
                }
                let preset = if ordered {
                    "NUMBERED_DECIMAL_ALPHA_ROMAN"
                } else {
                    "BULLET_DISC_CIRCLE_SQUARE"
                };
                reqs.push(create_bullets_req(p_start, p_end + extra, preset, tab_id));
            }

            running_offset += text_utf16 + 1;
        }
        if running_offset > 0 {
            delta_events.push((insert_at, true, running_offset));
        }
        if !reqs.is_empty() {
            ops_by_index.push((insert_at, 0, reqs));
        }
    }

    // Sort descending by `(anchor_index, priority)`: at the SAME index, existing-paragraph
    // edits/deletes (priority 1) execute BEFORE insertions right before that index (priority 0)!
    ops_by_index.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut flat: Vec<Value> = ops_by_index.into_iter().flat_map(|(_, _, r)| r).collect();

    // Append explicit table structural ops at the end, shifted by any preceding text/insert/delete
    // UTF-16 deltas so `table_start_index` / `InsertTable.index` is NEVER stale!
    for op in table_ops {
        let anchor = table_op_anchor(op);
        let shift: i64 = delta_events
            .iter()
            .filter(|&&(ev_a, is_ins, _)| ev_a < anchor || (is_ins && ev_a <= anchor))
            .map(|&(_, _, d)| d)
            .sum();
        flat.push(shift_table_op(op, shift).to_batch_request(tab_id));
    }

    flat
}

/// Emit `updateTextStyle` requests transforming `inherited` into `target` over `text` starting at
/// `content_start`. Emits inline-code (`Roboto Mono` + `#f1f3f4`) in a separate pass **BEFORE**
/// `bold`/`italic`/`strikethrough`/`link`, and always emits explicit clears (never `fields: ""`).
fn emit_style_diff_requests(
    content_start: i64,
    text: &str,
    inherited: &[CharStyle],
    target: &[CharStyle],
    tab_id: Option<&str>,
    reqs: &mut Vec<Value>,
) {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len().min(inherited.len()).min(target.len());
    let mut utf16_offsets = Vec::with_capacity(n + 1);
    let mut acc = 0i64;
    for &ch in &chars[..n] {
        utf16_offsets.push(acc);
        acc += ch.len_utf16() as i64;
    }
    utf16_offsets.push(acc);
    emit_style_diff_requests_with_offsets(
        content_start,
        &utf16_offsets,
        inherited,
        target,
        tab_id,
        reqs,
    );
}

fn emit_style_diff_requests_with_offsets(
    content_start: i64,
    utf16_offsets: &[i64],
    inherited: &[CharStyle],
    target: &[CharStyle],
    tab_id: Option<&str>,
    reqs: &mut Vec<Value>,
) {
    let n = utf16_offsets
        .len()
        .saturating_sub(1)
        .min(inherited.len())
        .min(target.len());
    if n == 0 {
        return;
    }

    // Track chars where code changed to `true` (so bold is re-asserted afterwards if needed!)
    let mut code_turned_on = vec![false; n];

    // Pass 1: Inline code (`weightedFontFamily` + `backgroundColor`) BEFORE bold/italic/strike/link
    let mut i = 0usize;
    while i < n {
        if inherited[i].code == target[i].code {
            i += 1;
            continue;
        }
        let want_code = target[i].code;
        let mut j = i + 1;
        while j < n && inherited[j].code != target[j].code && target[j].code == want_code {
            j += 1;
        }
        let s_u16 = content_start + utf16_offsets[i];
        let e_u16 = content_start + utf16_offsets[j];
        if e_u16 > s_u16 {
            reqs.push(update_inline_code_style_req(
                s_u16, e_u16, want_code, tab_id,
            ));
            if want_code {
                for slot in &mut code_turned_on[i..j] {
                    *slot = true;
                }
            }
        }
        i = j;
    }

    // Pass 2: `bold`, `italic`, `strikethrough`, and `link` with explicit false / clear semantics
    #[derive(Clone, PartialEq, Eq)]
    struct AttrDiff {
        bold: Option<bool>,
        italic: Option<bool>,
        strikethrough: Option<bool>,
        link: Option<Option<String>>,
    }

    let diff_at = |idx: usize| -> Option<AttrDiff> {
        let inh = &inherited[idx];
        let tgt = &target[idx];
        // Re-assert `bold: true` if code was just toggled on (Roboto Mono reset protection)
        let bold = if inh.bold != tgt.bold || (code_turned_on[idx] && tgt.bold) {
            Some(tgt.bold)
        } else {
            None
        };
        let italic = (inh.italic != tgt.italic).then_some(tgt.italic);
        let strikethrough = (inh.strikethrough != tgt.strikethrough).then_some(tgt.strikethrough);
        let link = (inh.link_url != tgt.link_url).then(|| tgt.link_url.clone());
        if bold.is_none() && italic.is_none() && strikethrough.is_none() && link.is_none() {
            None
        } else {
            Some(AttrDiff {
                bold,
                italic,
                strikethrough,
                link,
            })
        }
    };

    let mut i = 0usize;
    while i < n {
        let Some(d) = diff_at(i) else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < n && diff_at(j).as_ref() == Some(&d) {
            j += 1;
        }
        let s_u16 = content_start + utf16_offsets[i];
        let e_u16 = content_start + utf16_offsets[j];
        if e_u16 > s_u16 {
            if let Some(req) = update_text_attrs_req(
                s_u16,
                e_u16,
                d.bold,
                d.italic,
                d.strikethrough,
                d.link.as_ref(),
                tab_id,
            ) {
                reqs.push(req);
            }
        }
        i = j;
    }
}

/// Compute `(del_start_utf16, del_end_utf16, insert_text)` using common prefix & suffix trimming.
pub fn compute_minimal_utf16_diff(old: &str, new: &str) -> (i64, i64, String) {
    let (_, _, ds, de, ins) = compute_minimal_utf16_diff_detailed(old, new);
    (ds, de, ins)
}

fn compute_minimal_utf16_diff_detailed(old: &str, new: &str) -> (usize, usize, i64, i64, String) {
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
        prefix,
        suffix,
        del_start_utf16,
        del_start_utf16 + del_len_utf16,
        insert_text,
    )
}

// ---------------------------------------------------------------------------
// Patience Unique-Anchor Alignment & Optimistic-Concurrency Rebase
// ---------------------------------------------------------------------------

/// Result of attempting to rebase local edits against a newer remote revision after a
/// `writeControl.targetRevisionId` conflict.
#[derive(Debug, Clone)]
pub enum RebaseOutcome {
    /// No local edits overlapped with remote changes; ready to retry with rebased requests.
    CleanRebase {
        rebased_requests: Vec<Value>,
        new_revision_id: Option<String>,
    },
    /// At least one locally modified/deleted paragraph was also modified remotely.
    Conflict {
        conflicting_snippets: Vec<String>,
        new_revision_id: Option<String>,
    },
}

type ParaSig = (Option<u8>, Option<bool>, String);

/// Patience unique-anchor alignment returning sorted `(base_idx, remote_idx)` pairs.
fn patience_align(base_sigs: &[ParaSig], remote_sigs: &[ParaSig]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    patience_align_range(
        base_sigs,
        remote_sigs,
        0,
        base_sigs.len(),
        0,
        remote_sigs.len(),
        &mut out,
    );
    out.sort_by_key(|&(bi, _)| bi);
    out
}

fn patience_align_range(
    base: &[ParaSig],
    remote: &[ParaSig],
    b_lo: usize,
    b_hi: usize,
    r_lo: usize,
    r_hi: usize,
    out: &mut Vec<(usize, usize)>,
) {
    if b_lo >= b_hi || r_lo >= r_hi {
        return;
    }

    // 1. Trim identical leading/trailing signatures
    let mut bl = b_lo;
    let mut rl = r_lo;
    while bl < b_hi && rl < r_hi && base[bl] == remote[rl] {
        out.push((bl, rl));
        bl += 1;
        rl += 1;
    }
    let mut bh = b_hi;
    let mut rh = r_hi;
    let mut tail = Vec::new();
    while bh > bl && rh > rl && base[bh - 1] == remote[rh - 1] {
        bh -= 1;
        rh -= 1;
        tail.push((bh, rh));
    }

    if bl < bh && rl < rh {
        // 2. Find signatures occurring EXACTLY ONCE in both `base[bl..bh]` and `remote[rl..rh]`
        let mut b_counts: HashMap<&ParaSig, (usize, usize)> = HashMap::new();
        for (i, sig) in base.iter().enumerate().take(bh).skip(bl) {
            b_counts
                .entry(sig)
                .and_modify(|(c, _)| *c += 1)
                .or_insert((1, i));
        }
        let mut r_counts: HashMap<&ParaSig, (usize, usize)> = HashMap::new();
        for (j, sig) in remote.iter().enumerate().take(rh).skip(rl) {
            r_counts
                .entry(sig)
                .and_modify(|(c, _)| *c += 1)
                .or_insert((1, j));
        }

        let mut unique_matches: Vec<(usize, usize)> = Vec::new();
        for (i, sig) in base.iter().enumerate().take(bh).skip(bl) {
            if b_counts.get(sig).is_some_and(|(c, _)| *c == 1) {
                if let Some(&(1, j)) = r_counts.get(sig) {
                    unique_matches.push((i, j));
                }
            }
        }

        // 3. Patience LIS over matched remote indices
        let anchors = longest_increasing_pairs(&unique_matches);
        if !anchors.is_empty() {
            let mut cur_b = bl;
            let mut cur_r = rl;
            for (ab, ar) in anchors {
                patience_align_range(base, remote, cur_b, ab, cur_r, ar, out);
                out.push((ab, ar));
                cur_b = ab + 1;
                cur_r = ar + 1;
            }
            patience_align_range(base, remote, cur_b, bh, cur_r, rh, out);
        }
    }

    tail.reverse();
    out.extend(tail);
}

fn longest_increasing_pairs(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let n = pairs.len();
    let mut tails: Vec<usize> = Vec::new(); // indices into `pairs`
    let mut prev: Vec<Option<usize>> = vec![None; n];

    for (i, &(_, r_val)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&ti| pairs[ti].1 < r_val);
        if pos > 0 {
            prev[i] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }

    let mut res = Vec::new();
    let mut cur = tails.last().copied();
    while let Some(idx) = cur {
        res.push(pairs[idx]);
        cur = prev[idx];
    }
    res.reverse();
    res
}

/// Attempt to rebase local edits `(base -> local)` onto a freshly fetched `remote_doc` using
/// Patience unique-anchor alignment over `(heading_level, bullet_ordered, text)` signatures.
///
/// Guarantees:
/// - Remote-modified & locally-untouched paragraphs are ALWAYS preserved (never deleted!).
/// - Remote newly-added paragraphs are ALWAYS preserved!
/// - Non-overlapping local edits/insertions/deletions rebase onto fresh remote UTF-16 coordinates.
/// - True same-paragraph conflicts (both sides modified differently, or local deleted what remote
///   modified) abort cleanly with `RebaseOutcome::Conflict`.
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

    // 1. Align `base` -> `remote` via Patience unique-anchor alignment
    let base_sigs: Vec<ParaSig> = base.iter().map(EditableParagraph::signature).collect();
    let remote_sigs: Vec<ParaSig> = remote.iter().map(EditableParagraph::signature).collect();
    let anchors = patience_align(&base_sigs, &remote_sigs);

    // Map exact unchanged anchors AND positional 1-to-1 modified gaps between anchors!
    let mut base_to_remote: HashMap<usize, (usize, bool)> = HashMap::new(); // base_idx -> (remote_idx, remote_changed)
    let mut remote_to_base: HashMap<usize, (usize, bool)> = HashMap::new();

    for &(bi, ri) in &anchors {
        let changed = !base[bi].content_eq(&remote[ri]);
        base_to_remote.insert(bi, (ri, changed));
        remote_to_base.insert(ri, (bi, changed));
    }

    // Align modified paragraphs inside gaps between anchors when a gap has equal counts (or 1-to-1)
    let mut gap_bounds: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut prev_b = 0usize;
    let mut prev_r = 0usize;
    for &(bi, ri) in &anchors {
        if bi > prev_b || ri > prev_r {
            gap_bounds.push((prev_b, bi, prev_r, ri));
        }
        prev_b = bi + 1;
        prev_r = ri + 1;
    }
    if prev_b < base.len() || prev_r < remote.len() {
        gap_bounds.push((prev_b, base.len(), prev_r, remote.len()));
    }

    for (b_lo, b_hi, r_lo, r_hi) in gap_bounds {
        let b_cnt = b_hi - b_lo;
        let r_cnt = r_hi - r_lo;
        if b_cnt > 0 && b_cnt == r_cnt {
            // Same-size modified gap (e.g., collaborator edited paragraph in place)
            for k in 0..b_cnt {
                let bi = b_lo + k;
                let ri = r_lo + k;
                let changed = !base[bi].content_eq(&remote[ri]);
                base_to_remote.insert(bi, (ri, changed));
                remote_to_base.insert(ri, (bi, changed));
            }
        }
    }

    // 2. Index local edits relative to `base`
    let base_index_by_key: HashMap<&str, usize> = base
        .iter()
        .enumerate()
        .map(|(i, p)| (p.key.as_str(), i))
        .collect();
    let mut local_by_base_idx: HashMap<usize, &EditableParagraph> = HashMap::new();
    // Locally inserted paragraphs keyed by `Option<base_idx>` of the preceding base paragraph (`None` = before start)
    let mut local_inserts_after: HashMap<Option<usize>, Vec<&EditableParagraph>> = HashMap::new();
    let mut last_base_seen: Option<usize> = None;

    for lp in local {
        if let Some(&bi) = base_index_by_key.get(lp.key.as_str()) {
            local_by_base_idx.insert(bi, lp);
            last_base_seen = Some(bi);
        } else {
            local_inserts_after
                .entry(last_base_seen)
                .or_default()
                .push(lp);
        }
    }

    // 3. Check conflicts on any base paragraph that disappeared remotely (not mapped) yet was modified locally
    let mut conflicting_snippets = Vec::new();
    for (bi, bp) in base.iter().enumerate() {
        if base_to_remote.contains_key(&bi) {
            continue;
        }
        if let Some(lp) = local_by_base_idx.get(&bi) {
            if !bp.content_eq(lp) {
                let preview: String = lp.display_plain_text().chars().take(60).collect();
                conflicting_snippets.push(if preview.is_empty() {
                    "(modified paragraph removed/changed remotely)".to_string()
                } else {
                    preview
                });
            }
        }
    }

    // 4. Construct `rebased_local` in exact `remote` order, preserving ALL untouched remote edits
    //    and remote additions!
    let mut rebased_local: Vec<EditableParagraph> = Vec::with_capacity(remote.len() + local.len());

    // Any local insertions before the very first base paragraph
    if let Some(head_ins) = local_inserts_after.get(&None) {
        for lp in head_ins {
            let mut cloned = (*lp).clone();
            cloned.orig_start_index = None;
            cloned.orig_end_index = None;
            rebased_local.push(cloned);
        }
    }

    for (ri, rp) in remote.iter().enumerate() {
        match remote_to_base.get(&ri) {
            None => {
                // Brand-new paragraph inserted remotely by a collaborator -> PRESERVE untouched!
                rebased_local.push(rp.clone());
            }
            Some(&(bi, remote_changed)) => {
                let bp = &base[bi];
                match local_by_base_idx.get(&bi) {
                    None => {
                        // Locally deleted paragraph
                        if remote_changed {
                            // Collaborator edited the paragraph we deleted -> true conflict!
                            let preview: String =
                                rp.display_plain_text().chars().take(60).collect();
                            conflicting_snippets.push(format!("Deleted vs remote edit: {preview}"));
                        }
                        // Else: remote untouched -> omit from `rebased_local` so our delete applies!
                    }
                    Some(lp) => {
                        let local_changed = !bp.content_eq(lp);
                        if !local_changed {
                            // Untouched locally -> KEEP remote's version (preserves collaborator edits!)
                            rebased_local.push(rp.clone());
                        } else if !remote_changed || lp.content_eq(rp) {
                            // Modified locally, untouched remotely (or identical edit) -> apply local onto remote coords!
                            let mut updated = (*lp).clone();
                            updated.key = rp.key.clone();
                            updated.orig_start_index = rp.orig_start_index;
                            updated.orig_end_index = rp.orig_end_index;
                            updated.table_cell = rp.table_cell;
                            rebased_local.push(updated);
                        } else {
                            // Both modified the same paragraph differently -> genuine conflict!
                            let preview: String =
                                lp.display_plain_text().chars().take(60).collect();
                            conflicting_snippets.push(if preview.is_empty() {
                                "(conflicting paragraph edit)".to_string()
                            } else {
                                preview
                            });
                        }
                    }
                }

                // Append any local paragraphs inserted right after `bp`
                if let Some(after_ins) = local_inserts_after.get(&Some(bi)) {
                    for lp in after_ins {
                        let mut cloned = (*lp).clone();
                        cloned.orig_start_index = None;
                        cloned.orig_end_index = None;
                        rebased_local.push(cloned);
                    }
                }
            }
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

fn named_style_for_heading(heading_level: Option<u8>) -> &'static str {
    match heading_level {
        Some(1) => "HEADING_1",
        Some(2) => "HEADING_2",
        Some(3) => "HEADING_3",
        Some(4) => "HEADING_4",
        Some(5) => "HEADING_5",
        Some(6) => "HEADING_6",
        _ => "NORMAL_TEXT",
    }
}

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

fn update_quote_style_req(start: i64, end: i64, enabled: bool, tab_id: Option<&str>) -> Value {
    if enabled {
        json!({
            "updateParagraphStyle": {
                "range": range_json(start, end, tab_id),
                "paragraphStyle": {
                    "borderLeft": {
                        "color": {
                            "color": {
                                "rgbColor": { "red": 0.65, "green": 0.68, "blue": 0.74 }
                            }
                        },
                        "width": { "magnitude": 3.0, "unit": "PT" },
                        "padding": { "magnitude": 10.0, "unit": "PT" },
                        "dashStyle": "SOLID"
                    },
                    "indentStart": { "magnitude": 18.0, "unit": "PT" }
                },
                "fields": "borderLeft,indentStart"
            }
        })
    } else {
        json!({
            "updateParagraphStyle": {
                "range": range_json(start, end, tab_id),
                "paragraphStyle": {
                    "indentStart": { "magnitude": 0.0, "unit": "PT" }
                },
                "fields": "borderLeft,indentStart"
            }
        })
    }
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

fn clear_bullet_indent_req(start: i64, end: i64, tab_id: Option<&str>) -> Value {
    json!({
        "updateParagraphStyle": {
            "range": range_json(start, end, tab_id),
            "paragraphStyle": {
                "indentStart": { "magnitude": 0.0, "unit": "PT" },
                "indentFirstLine": { "magnitude": 0.0, "unit": "PT" }
            },
            "fields": "indentStart,indentFirstLine"
        }
    })
}

/// Separate `updateTextStyle` for inline code (`Roboto Mono` + `#f1f3f4`), emitted BEFORE
/// `bold`/`italic`/`strikethrough`/`link` so font updates never clobber bold!
fn update_inline_code_style_req(
    start: i64,
    end: i64,
    enabled: bool,
    tab_id: Option<&str>,
) -> Value {
    if enabled {
        // #f1f3f4 -> (241/255, 243/255, 244/255)
        json!({
            "updateTextStyle": {
                "range": range_json(start, end, tab_id),
                "textStyle": {
                    "weightedFontFamily": { "fontFamily": "Roboto Mono" },
                    "backgroundColor": {
                        "color": {
                            "rgbColor": {
                                "red": 241.0 / 255.0,
                                "green": 243.0 / 255.0,
                                "blue": 244.0 / 255.0
                            }
                        }
                    }
                },
                "fields": "weightedFontFamily,backgroundColor"
            }
        })
    } else {
        json!({
            "updateTextStyle": {
                "range": range_json(start, end, tab_id),
                "textStyle": {},
                "fields": "weightedFontFamily,backgroundColor"
            }
        })
    }
}

/// Emit `updateTextStyle` for `bold`, `italic`, `strikethrough`, and `link` with explicit `false`
/// and empty-field clearing (NEVER returns `fields: ""`).
fn update_text_attrs_req(
    start: i64,
    end: i64,
    bold: Option<bool>,
    italic: Option<bool>,
    strikethrough: Option<bool>,
    link: Option<&Option<String>>,
    tab_id: Option<&str>,
) -> Option<Value> {
    let mut style = serde_json::Map::new();
    let mut fields = Vec::new();
    if let Some(b) = bold {
        style.insert("bold".into(), json!(b));
        fields.push("bold");
    }
    if let Some(i) = italic {
        style.insert("italic".into(), json!(i));
        fields.push("italic");
    }
    if let Some(s) = strikethrough {
        style.insert("strikethrough".into(), json!(s));
        fields.push("strikethrough");
    }
    if let Some(l) = link {
        if let Some(url) = l {
            style.insert("link".into(), json!({ "url": url }));
        }
        // When `l` is `None`, omitting `"link"` from `textStyle` while listing `"link"` in
        // `fields` explicitly removes the hyperlink in Google Docs API v1!
        fields.push("link");
    }
    if fields.is_empty() {
        return None;
    }
    Some(json!({
        "updateTextStyle": {
            "range": range_json(start, end, tab_id),
            "textStyle": Value::Object(style),
            "fields": fields.join(",")
        }
    }))
}

/// Deterministically compute exact post-`batchUpdate` UTF-16 `[orig_start_index, orig_end_index)`
/// coordinates for every paragraph in `edited`, enabling zero-extra-roundtrip fast saves on
/// large documents when no structural table ops occurred and `batchUpdate` returned `requiredRevisionId`.
///
/// Returns `None` if coordinates cannot be determined with 100% certainty (triggering a safe
/// fallback `documents.get` refresh).
pub fn compute_post_save_paragraphs(
    base: &[EditableParagraph],
    edited: &[EditableParagraph],
) -> Option<Vec<EditableParagraph>> {
    let base_map: HashMap<&str, &EditableParagraph> =
        base.iter().map(|p| (p.key.as_str(), p)).collect();
    let edited_keys: HashSet<&str> = edited.iter().map(|p| p.key.as_str()).collect();

    // Events: `(anchor_index, is_insertion, utf16_delta)`
    let mut events: Vec<(i64, bool, i64)> = Vec::new();

    // 1. Deleted base paragraphs
    for bp in base {
        if !edited_keys.contains(bp.key.as_str()) {
            if bp.table_cell.is_some() {
                return None;
            }
            let (s, e) = (bp.orig_start_index?, bp.orig_end_index?);
            if e <= s || s < 1 {
                return None;
            }
            events.push((s, false, -(e - s)));
        }
    }

    // 2. Modified existing paragraphs
    let mut own_deltas: HashMap<&str, i64> = HashMap::new();
    for ep in edited {
        let Some(bp) = base_map.get(ep.key.as_str()) else {
            continue;
        };
        let (s, e) = (bp.orig_start_index?, bp.orig_end_index?);
        if e <= s || s < 1 {
            return None;
        }
        // Conservative fallback for nested bullet tab-consumption edge cases
        if bp.bullet_nesting != ep.bullet_nesting && ep.bullet_nesting > 0 {
            return None;
        }
        let delta = ep.total_utf16_len() - bp.total_utf16_len();
        if delta != 0 {
            events.push((s, false, delta));
        }
        own_deltas.insert(ep.key.as_str(), delta);
    }

    // 3. Newly inserted top-level paragraphs (exact same anchor resolution as `build_surgical_batch_requests`)
    let first_top_start = base
        .iter()
        .filter(|p| p.table_cell.is_none())
        .filter_map(|p| p.orig_start_index)
        .min()
        .unwrap_or(1)
        .max(1);
    let mut insertion_offsets: HashMap<usize, (i64, i64, i64)> = HashMap::new();
    let mut group_running: HashMap<i64, i64> = HashMap::new();

    for (idx, ep) in edited.iter().enumerate() {
        if base_map.contains_key(ep.key.as_str()) {
            continue;
        }
        if ep.table_cell.is_some() {
            return None;
        }
        if ep.bullet_ordered.is_some() && ep.bullet_nesting > 0 {
            return None;
        }
        let insert_at = edited[..idx]
            .iter()
            .rev()
            .filter(|p| p.table_cell.is_none())
            .find_map(|p| p.orig_end_index)
            .unwrap_or(first_top_start)
            .max(1);
        let clean_text: String = ep.text.chars().filter(|&c| c != ATOMIC_SENTINEL).collect();
        let para_utf16 = utf16_len(&clean_text) + 1;
        let offset = group_running.entry(insert_at).or_insert(0);
        insertion_offsets.insert(idx, (insert_at, *offset, para_utf16));
        *offset += para_utf16;
    }
    for (insert_at, total_len) in group_running {
        if total_len > 0 {
            events.push((insert_at, true, total_len));
        }
    }

    // 4. Compute exact post-save coordinates for every paragraph in `edited`
    let mut out = Vec::with_capacity(edited.len());
    for (idx, ep) in edited.iter().enumerate() {
        let mut updated = ep.clone();
        if let Some(bp) = base_map.get(ep.key.as_str()) {
            let (s, e) = (bp.orig_start_index?, bp.orig_end_index?);
            let shift_before: i64 = events
                .iter()
                .filter(|&&(ev_a, is_ins, _)| ev_a < s || (is_ins && ev_a <= s))
                .map(|&(_, _, d)| d)
                .sum();
            let own_delta = own_deltas.get(ep.key.as_str()).copied().unwrap_or(0);
            let ns = s + shift_before;
            let ne = e + shift_before + own_delta;
            if ns < 1 || ne <= ns {
                return None;
            }
            updated.orig_start_index = Some(ns);
            updated.orig_end_index = Some(ne);
        } else {
            let &(insert_at, offset_in_group, para_utf16) = insertion_offsets.get(&idx)?;
            let shift_before: i64 = events
                .iter()
                .filter(|&&(ev_a, _, _)| ev_a < insert_at)
                .map(|&(_, _, d)| d)
                .sum();
            let ns = insert_at + shift_before + offset_in_group;
            let ne = ns + para_utf16;
            if ns < 1 || ne <= ns {
                return None;
            }
            updated.orig_start_index = Some(ns);
            updated.orig_end_index = Some(ne);
        }
        out.push(updated);
    }
    Some(out)
}

/// Re-anchor a queued or failed batch's `target_paragraphs` onto a fresh post-save / remote
/// [`ParsedDocTab`] so queued batches and `ForceSave` NEVER dispatch stale UTF-16 coordinates!
pub fn reanchor_paragraphs_to_tab(
    old_base: &[EditableParagraph],
    target: &[EditableParagraph],
    fresh_tab: &ParsedDocTab,
) -> (Vec<EditableParagraph>, Vec<EditableParagraph>) {
    let fresh = extract_editable_paragraphs(fresh_tab);
    if fresh.is_empty() {
        return (old_base.to_vec(), target.to_vec());
    }
    let old_base_map: HashMap<&str, &EditableParagraph> =
        old_base.iter().map(|p| (p.key.as_str(), p)).collect();
    let mut used = vec![false; fresh.len()];
    let mut reanchored = Vec::with_capacity(target.len());
    for tp in target {
        let mut updated = tp.clone();
        let matched = fresh
            .iter()
            .enumerate()
            .find(|(fi, fp)| !used[*fi] && fp.key == tp.key)
            .or_else(|| {
                old_base_map.get(tp.key.as_str()).and_then(|ob| {
                    let sig = ob.signature();
                    fresh
                        .iter()
                        .enumerate()
                        .find(|(fi, fp)| !used[*fi] && fp.signature() == sig)
                })
            })
            .or_else(|| {
                let sig = tp.signature();
                fresh
                    .iter()
                    .enumerate()
                    .find(|(fi, fp)| !used[*fi] && fp.signature() == sig)
            });
        if let Some((fi, fp)) = matched {
            used[fi] = true;
            updated.key = fp.key.clone();
            updated.orig_start_index = fp.orig_start_index;
            updated.orig_end_index = fp.orig_end_index;
            updated.table_cell = fp.table_cell;
        } else {
            // Pure new insertion: ensure it has no stale coordinates from a prior revision
            updated.orig_start_index = None;
            updated.orig_end_index = None;
        }
        reanchored.push(updated);
    }
    (fresh, reanchored)
}

/// Re-anchor queued or failed [`TableStructuralOp`]s onto a fresh post-save / remote
/// [`ParsedDocTab`] so `table_start_index` and `InsertTable.index` match fresh coordinates!
pub fn reanchor_table_ops_to_tab(
    old_base: &[EditableParagraph],
    fresh_base: &[EditableParagraph],
    table_ops: &[TableStructuralOp],
    fresh_tab: &ParsedDocTab,
) -> Vec<TableStructuralOp> {
    if table_ops.is_empty() {
        return Vec::new();
    }

    // Fresh table start indices in document order.
    let fresh_tables: Vec<i64> = fresh_tab
        .blocks
        .iter()
        .filter_map(|b| match b {
            DocBlock::Table { start_index, .. } => Some(*start_index),
            _ => None,
        })
        .collect();

    // Old table start indices `(table_block_idx, old_table_start_index)` in document order.
    let mut old_tables: Vec<(usize, i64)> = Vec::new();
    for p in old_base {
        if let Some((tb, old_ts, _, _)) = p.table_cell {
            if !old_tables.iter().any(|(id, _)| *id == tb) {
                old_tables.push((tb, old_ts));
            }
        }
    }
    old_tables.sort_by_key(|(_, ts)| *ts);

    // Helper: compute coordinate delta for an arbitrary UTF-16 index using the nearest old anchor
    // paragraph matched in `fresh_base`.
    let fresh_top_segment_end = fresh_base
        .iter()
        .filter(|p| p.table_cell.is_none())
        .filter_map(|p| p.orig_end_index)
        .max()
        .unwrap_or(2);

    let shift_index_by_anchor = |old_idx: i64| -> i64 {
        let anchor_old = old_base
            .iter()
            .filter(|p| p.table_cell.is_none())
            .filter(|p| p.orig_start_index.is_some_and(|s| s <= old_idx))
            .max_by_key(|p| p.orig_start_index.unwrap_or(0))
            .or_else(|| {
                old_base
                    .iter()
                    .find(|p| p.table_cell.is_none() && p.orig_start_index.is_some())
            });
        let Some(old_p) = anchor_old else {
            return old_idx.clamp(1, (fresh_top_segment_end - 1).max(1));
        };
        let old_sig = old_p.signature();
        let matched_fresh = fresh_base
            .iter()
            .find(|fp| fp.table_cell.is_none() && fp.key == old_p.key)
            .or_else(|| {
                fresh_base
                    .iter()
                    .find(|fp| fp.table_cell.is_none() && fp.signature() == old_sig)
            });
        let delta = match (
            old_p.orig_start_index,
            matched_fresh.and_then(|f| f.orig_start_index),
        ) {
            (Some(os), Some(fs)) => {
                // If `old_idx` was at/near the end of the anchor paragraph, follow its end delta!
                if let (Some(oe), Some(fe)) = (
                    old_p.orig_end_index,
                    matched_fresh.and_then(|f| f.orig_end_index),
                ) {
                    if old_idx >= oe - 1 {
                        fe - oe
                    } else {
                        fs - os
                    }
                } else {
                    fs - os
                }
            }
            _ => 0,
        };
        (old_idx + delta).clamp(1, (fresh_top_segment_end - 1).max(1))
    };

    let map_table_start = |old_tstart: i64| -> i64 {
        if !fresh_tables.is_empty() && !old_tables.is_empty() {
            if let Some(ord) = old_tables.iter().position(|&(_, ts)| ts == old_tstart) {
                if let Some(&fresh_ts) = fresh_tables.get(ord) {
                    return fresh_ts;
                }
            }
        }
        shift_index_by_anchor(old_tstart)
    };

    table_ops
        .iter()
        .map(|op| match op.clone() {
            TableStructuralOp::InsertRowBelow {
                table_start_index,
                row_index,
                col_index,
            } => TableStructuralOp::InsertRowBelow {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
            },
            TableStructuralOp::InsertRowAbove {
                table_start_index,
                row_index,
                col_index,
            } => TableStructuralOp::InsertRowAbove {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
            },
            TableStructuralOp::DeleteRow {
                table_start_index,
                row_index,
                col_index,
            } => TableStructuralOp::DeleteRow {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
            },
            TableStructuralOp::InsertColRight {
                table_start_index,
                row_index,
                col_index,
            } => TableStructuralOp::InsertColRight {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
            },
            TableStructuralOp::InsertColLeft {
                table_start_index,
                row_index,
                col_index,
            } => TableStructuralOp::InsertColLeft {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
            },
            TableStructuralOp::DeleteCol {
                table_start_index,
                row_index,
                col_index,
            } => TableStructuralOp::DeleteCol {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
            },
            TableStructuralOp::MergeCells {
                table_start_index,
                row_index,
                col_index,
                row_span,
                col_span,
            } => TableStructuralOp::MergeCells {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
                row_span,
                col_span,
            },
            TableStructuralOp::UnmergeCells {
                table_start_index,
                row_index,
                col_index,
                row_span,
                col_span,
            } => TableStructuralOp::UnmergeCells {
                table_start_index: map_table_start(table_start_index),
                row_index,
                col_index,
                row_span,
                col_span,
            },
            TableStructuralOp::InsertTable { index, rows, cols } => {
                TableStructuralOp::InsertTable {
                    index: shift_index_by_anchor(index),
                    rows,
                    cols,
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::doc::GoogleDocument;

    fn mk_para(key: &str, text: &str, start: i64, end: i64) -> EditableParagraph {
        EditableParagraph {
            key: key.into(),
            text: text.into(),
            heading_level: None,
            bullet_ordered: None,
            bullet_nesting: 0,
            is_quote: false,
            is_code_block: false,
            formats: vec![],
            atomics: vec![],
            orig_start_index: Some(start),
            orig_end_index: Some(end),
            table_cell: None,
        }
    }

    #[test]
    fn minimal_utf16_diff_handles_emoji_surrogate_pairs() {
        // "🚀" is 2 UTF-16 code units!
        let (ds, de, ins) = compute_minimal_utf16_diff("🚀 launch v1", "🚀 launch v2");
        assert_eq!(ds, 11);
        assert_eq!(de, 12);
        assert_eq!(ins, "2");
    }

    #[test]
    fn atomic_smart_chip_occupies_exact_1_utf16_unit() {
        let doc_json = serde_json::json!({
            "documentId": "d1",
            "title": "Chips",
            "body": {
                "content": [{
                    "startIndex": 1,
                    "endIndex": 12,
                    "paragraph": {
                        "elements": [
                            { "textRun": { "content": "Hi " } },
                            { "person": { "personProperties": { "name": "Alice Rivera", "email": "alice@example.com" } } },
                            { "textRun": { "content": " ok!\n" } }
                        ]
                    }
                }]
            }
        });
        let raw: GoogleDocument = serde_json::from_value(doc_json).unwrap();
        let parsed = ParsedDocument::from_google_doc(&raw);
        let base = extract_editable_paragraphs(&parsed.tabs[0]);
        assert_eq!(base.len(), 1);
        // "Hi " (3) + ATOMIC_SENTINEL (1) + " ok!" (4) = 8 UTF-16 code units
        assert_eq!(base[0].char_len(), 8);
        assert_eq!(utf16_len(&base[0].text), 8);
        assert_eq!(base[0].atomics.len(), 1);
        assert_eq!(base[0].atomics[0].char_pos, 3);

        // Edit "!" -> "?" at end: index should be 1 + 7 = 8 (NOT shifted by "@Alice Rivera"!)
        let mut edited = base.clone();
        edited[0].text = format!("Hi {} ok?", ATOMIC_SENTINEL);
        let reqs = build_surgical_batch_requests(&base, &edited, &[], None);
        assert_eq!(reqs[0]["deleteContentRange"]["range"]["startIndex"], 8);
        assert_eq!(reqs[0]["deleteContentRange"]["range"]["endIndex"], 9);
        assert_eq!(reqs[1]["insertText"]["location"]["index"], 8);
        assert_eq!(reqs[1]["insertText"]["text"], "?");
    }

    #[test]
    fn toggling_off_styles_and_code_ordering_emit_explicit_fields() {
        let mut base = mk_para("p:0", "hello world", 1, 13);
        base.formats.push(EditableFormatSpan {
            start_char: 0,
            end_char: 5,
            bold: true,
            italic: true,
            strikethrough: true,
            code: true,
            link_url: Some("https://example.com".into()),
        });
        let mut edited = base.clone();
        edited.formats.clear();

        let reqs = build_surgical_batch_requests(&[base], &[edited], &[], None);
        assert_eq!(reqs.len(), 2);
        // 1st req clears code (weightedFontFamily,backgroundColor)
        assert_eq!(
            reqs[0]["updateTextStyle"]["fields"],
            "weightedFontFamily,backgroundColor"
        );
        // 2nd req explicitly clears bold:false, italic:false, strikethrough:false, and link
        let fields = reqs[1]["updateTextStyle"]["fields"].as_str().unwrap();
        assert!(fields.contains("bold"));
        assert!(fields.contains("italic"));
        assert!(fields.contains("strikethrough"));
        assert!(fields.contains("link"));
        assert_eq!(reqs[1]["updateTextStyle"]["textStyle"]["bold"], false);
        assert_eq!(reqs[1]["updateTextStyle"]["textStyle"]["italic"], false);
        assert_eq!(
            reqs[1]["updateTextStyle"]["textStyle"]["strikethrough"],
            false
        );
        assert!(reqs[1]["updateTextStyle"]["textStyle"]
            .get("link")
            .is_none());
    }

    #[test]
    fn inline_code_emits_before_bold_and_zero_link_bleed_clears_link() {
        // Test 1: code + bold emitted in separate requests with code FIRST
        let base = mk_para("p:0", "token", 1, 7);
        let mut edited = base.clone();
        edited.formats.push(EditableFormatSpan {
            start_char: 0,
            end_char: 5,
            bold: true,
            italic: false,
            strikethrough: false,
            code: true,
            link_url: None,
        });
        let reqs = build_surgical_batch_requests(&[base], &[edited], &[], None);
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0]["updateTextStyle"]["fields"],
            "weightedFontFamily,backgroundColor"
        );
        assert_eq!(
            reqs[0]["updateTextStyle"]["textStyle"]["weightedFontFamily"]["fontFamily"],
            "Roboto Mono"
        );
        assert_eq!(reqs[1]["updateTextStyle"]["fields"], "bold");
        assert_eq!(reqs[1]["updateTextStyle"]["textStyle"]["bold"], true);

        // Test 2: Zero link-bleed when typing immediately after hyperlink end
        let mut link_base = mk_para("p:0", "docs", 1, 6);
        link_base.formats.push(EditableFormatSpan {
            start_char: 0,
            end_char: 4,
            bold: false,
            italic: false,
            strikethrough: false,
            code: false,
            link_url: Some("https://docs.google.com".into()),
        });
        let mut link_edited = link_base.clone();
        link_edited.text = "docs plain".into();
        let reqs2 = build_surgical_batch_requests(&[link_base], &[link_edited], &[], None);
        assert!(reqs2.iter().any(|r| {
            r["updateTextStyle"]["fields"] == "link"
                && r["updateTextStyle"]["range"]["startIndex"] == 5
                && r["updateTextStyle"]["range"]["endIndex"] == 11
                && r["updateTextStyle"]["textStyle"].get("link").is_none()
        }));
    }

    #[test]
    fn delete_bullets_clears_indent_and_multi_insert_preserves_order() {
        let mut base = mk_para("p:0", "Item one", 1, 10);
        base.bullet_ordered = Some(false);
        let mut edited = base.clone();
        edited.bullet_ordered = None;

        let reqs = build_surgical_batch_requests(&[base.clone()], &[edited], &[], None);
        assert!(reqs
            .iter()
            .any(|r| r.get("deleteParagraphBullets").is_some()));
        assert!(reqs
            .iter()
            .any(|r| { r["updateParagraphStyle"]["fields"] == "indentStart,indentFirstLine" }));

        // Multi-paragraph insertion after same anchor preserves order
        let mut n1 = EditableParagraph::new_empty("new:1".into(), None);
        n1.text = "First new".into();
        let mut n2 = EditableParagraph::new_empty("new:2".into(), None);
        n2.text = "Second new".into();
        let reqs_ins = build_surgical_batch_requests(&[base.clone()], &[base, n1, n2], &[], None);
        let texts: Vec<&str> = reqs_ins
            .iter()
            .filter_map(|r| r["insertText"]["text"].as_str())
            .filter(|t| *t != "\n")
            .collect();
        assert_eq!(texts, vec!["First new", "Second new"]);
    }

    #[test]
    fn patience_rebase_preserves_collaborator_edits_and_detects_true_conflicts() {
        let remote_json = r#"{
          "documentId": "doc1",
          "title": "RFC",
          "revisionId": "rev-2",
          "body": {
            "content": [
              { "startIndex": 1, "endIndex": 20, "paragraph": { "elements": [{ "textRun": { "content": "Remote header edit\n" } }] } },
              { "startIndex": 20, "endIndex": 32, "paragraph": { "elements": [{ "textRun": { "content": "Second line\n" } }] } },
              { "startIndex": 32, "endIndex": 50, "paragraph": { "elements": [{ "textRun": { "content": "Collaborator adds\n" } }] } }
            ]
          }
        }"#;
        let remote_raw: GoogleDocument = serde_json::from_str(remote_json).unwrap();
        let remote_parsed = ParsedDocument::from_google_doc(&remote_raw);

        let base = vec![
            mk_para("p:0", "Original header", 1, 17),
            mk_para("p:1", "Second line", 17, 29),
        ];

        // Non-overlapping: local edits p:1 while remote edited p:0 AND added p:2!
        let mut local_clean = base.clone();
        local_clean[1].text = "Second line updated".into();
        match rebase_edits_against_remote(&base, &local_clean, &[], &remote_parsed, 0) {
            RebaseOutcome::CleanRebase {
                rebased_requests,
                new_revision_id,
            } => {
                assert_eq!(new_revision_id.as_deref(), Some("rev-2"));
                // MUST NOT delete p:0 ("Remote header edit") or p:2 ("Collaborator adds")!
                assert!(rebased_requests
                    .iter()
                    .all(|r| r.get("deleteContentRange").is_none()));
                // MUST insert " updated" at remote's p:1 end (20 + 11 = 31)!
                assert_eq!(rebased_requests[0]["insertText"]["location"]["index"], 31);
                assert_eq!(rebased_requests[0]["insertText"]["text"], " updated");
            }
            RebaseOutcome::Conflict { .. } => panic!("Expected clean rebase"),
        }

        // Overlapping: local ALSO edits p:0 differently -> MUST report conflict!
        let mut local_conflict = base.clone();
        local_conflict[0].text = "My conflicting header".into();
        assert!(matches!(
            rebase_edits_against_remote(&base, &local_conflict, &[], &remote_parsed, 0),
            RebaseOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn compute_post_save_paragraphs_matches_exact_utf16_indices_and_is_fast_on_large_doc() {
        // Synthetic 20-page document (800 paragraphs)
        let mut base = Vec::with_capacity(800);
        let mut idx = 1i64;
        for i in 0..800 {
            let text = format!("Paragraph {i:04}: The quick brown fox jumps over the lazy dog.");
            let len = utf16_len(&text) + 1;
            base.push(mk_para(&format!("p:{i}"), &text, idx, idx + len));
            idx += len;
        }

        // Small chunk edit in the middle + 1 insertion + 1 deletion
        let mut edited = base.clone();
        edited[400].text.push_str(" [edited]"); // +9 UTF-16 units
        let mut inserted = EditableParagraph::new_empty("new:1".into(), None);
        inserted.text = "Brand new line".into(); // 14 + 1 = 15 UTF-16 units
        edited.insert(401, inserted);
        let del_len = base[600].orig_end_index.unwrap() - base[600].orig_start_index.unwrap();
        edited.remove(601); // original p:600 shifted to 601 after insert

        let t0 = std::time::Instant::now();
        let reqs = build_surgical_batch_requests(&base, &edited, &[], None);
        let post = compute_post_save_paragraphs(&base, &edited).expect("fast post-save indices");
        let elapsed = t0.elapsed();

        assert!(!reqs.is_empty());
        assert!(
            elapsed.as_millis() < 100,
            "800-paragraph surgical diff + index update took {:?}",
            elapsed
        );

        // Paragraphs before 400 stay untouched
        assert_eq!(post[399].orig_start_index, base[399].orig_start_index);
        assert_eq!(post[399].orig_end_index, base[399].orig_end_index);
        // Paragraph 400 expanded by +9
        assert_eq!(post[400].orig_start_index, base[400].orig_start_index);
        assert_eq!(
            post[400].orig_end_index,
            Some(base[400].orig_end_index.unwrap() + 9)
        );
        // Inserted paragraph sits immediately after p:400
        assert_eq!(post[401].orig_start_index, post[400].orig_end_index);
        assert_eq!(
            post[401].orig_end_index,
            Some(post[400].orig_end_index.unwrap() + 15)
        );
        // Original p:401 (now at 402) shifted by +9 + 15 = +24
        assert_eq!(
            post[402].orig_start_index,
            Some(base[401].orig_start_index.unwrap() + 24)
        );
        // Original p:601 (now at 601 after removing p:600) shifted by +24 - del_len
        assert_eq!(
            post[601].orig_start_index,
            Some(base[601].orig_start_index.unwrap() + 24 - del_len)
        );

        // Verify a second sequential small edit on top of `post` produces exact surgical request!
        let mut edited2 = post.clone();
        edited2[401].text.push('!');
        let reqs2 = build_surgical_batch_requests(&post, &edited2, &[], None);
        assert_eq!(reqs2.len(), 1);
        assert_eq!(reqs2[0]["insertText"]["text"], "!");
        assert_eq!(
            reqs2[0]["insertText"]["location"]["index"],
            post[401].orig_start_index.unwrap() + 14
        );
    }

    #[test]
    fn wave5a_segmented_atomic_diff_and_new_paragraph_edge_cases() {
        // 1. Editing BOTH before and after an atomic chip MUST NOT delete the chip!
        let mut chip_base = mk_para("p:0", &format!("Hi {} ok", ATOMIC_SENTINEL), 1, 8);
        chip_base.atomics.push(AtomicInlineElement {
            char_pos: 3,
            kind: AtomicInlineKind::FootnoteRef("1".into()),
        });
        let mut chip_edited = chip_base.clone();
        chip_edited.text = format!("Hello {} great", ATOMIC_SENTINEL);
        chip_edited.atomics[0].char_pos = 6;
        let reqs = build_surgical_batch_requests(&[chip_base], &[chip_edited], &[], None);
        // No delete range may cover the chip at server index 1 + 3 = 4!
        for r in &reqs {
            if let Some(dr) = r.get("deleteContentRange") {
                let s = dr["range"]["startIndex"].as_i64().unwrap();
                let e = dr["range"]["endIndex"].as_i64().unwrap();
                assert!(e <= 4 || s > 4, "chip at index 4 was deleted by {dr}");
            }
        }

        // 2. Appending after final paragraph uses `segment_end - 1` (never >= segment_end!)
        //    and inserting BEFORE paragraph 0 uses index 1 (NOT end of doc!)
        let p0 = mk_para("p:0", "First", 1, 7);
        let p1 = mk_para("p:1", "Last", 7, 12);
        let mut head = EditableParagraph::new_empty("new:head".into(), None);
        head.text = "BeforeFirst".into();
        let mut tail = EditableParagraph::new_empty("new:tail".into(), None);
        tail.text = "AfterLast".into();
        let reqs_ht = build_surgical_batch_requests(
            &[p0.clone(), p1.clone()],
            &[head, p0, p1, tail],
            &[],
            None,
        );
        // First insertText at tail MUST split at index 11 (`12 - 1`), NOT 12!
        let first_ins = reqs_ht
            .iter()
            .find(|r| r.get("insertText").is_some())
            .unwrap();
        assert_eq!(first_ins["insertText"]["location"]["index"], 11);
        assert_eq!(first_ins["insertText"]["text"], "\n");
        // Head insertion MUST be at index 1!
        assert!(reqs_ht
            .iter()
            .any(|r| r["insertText"]["location"]["index"] == 1
                && r["insertText"]["text"] == "BeforeFirst"));

        // 3. Same-index tie-breaker: editing `p:1` (at 7) + inserting before `p:1` (at 7)
        //    MUST run `p:1`'s edit BEFORE inserting the new paragraph!
        let p0b = mk_para("p:0", "Alpha", 1, 7);
        let p1b = mk_para("p:1", "Beta", 7, 12);
        let mut mid = EditableParagraph::new_empty("new:mid".into(), None);
        mid.text = "Middle".into();
        let mut p1b_ed = p1b.clone();
        p1b_ed.text = "Beta!".into();
        let reqs_tie =
            build_surgical_batch_requests(&[p0b.clone(), p1b], &[p0b, mid, p1b_ed], &[], None);
        let pos_beta = reqs_tie
            .iter()
            .position(|r| r["insertText"]["text"] == "!")
            .expect("edit to p:1");
        let pos_mid = reqs_tie
            .iter()
            .position(|r| r["insertText"]["text"] == "Middle")
            .expect("insert mid");
        assert!(
            pos_beta < pos_mid,
            "existing para edit at anchor 7 must run BEFORE insertion before anchor 7"
        );
    }

    #[test]
    fn reanchor_table_ops_updates_table_start_and_insert_table_index() {
        let old_doc_json = r#"{
          "documentId": "t-reanchor",
          "title": "Reanchor",
          "body": {
            "content": [
              { "startIndex": 1, "endIndex": 6, "paragraph": { "elements": [{ "startIndex": 1, "endIndex": 6, "textRun": { "content": "Intro\n" } }] } },
              {
                "startIndex": 6,
                "endIndex": 20,
                "table": {
                  "tableRows": [
                    { "tableCells": [{ "content": [{ "startIndex": 9, "endIndex": 12, "paragraph": { "elements": [{ "startIndex": 9, "endIndex": 12, "textRun": { "content": "A1\n" } }] } }] }] }
                  ]
                }
              },
              { "startIndex": 20, "endIndex": 25, "paragraph": { "elements": [{ "startIndex": 20, "endIndex": 25, "textRun": { "content": "Tail\n" } }] } }
            ]
          }
        }"#;
        // Fresh doc has +10 chars inserted in Intro, shifting table from 6 -> 16 and Tail from 20..25 -> 30..35!
        let fresh_doc_json = r#"{
          "documentId": "t-reanchor",
          "title": "Reanchor",
          "body": {
            "content": [
              { "startIndex": 1, "endIndex": 16, "paragraph": { "elements": [{ "startIndex": 1, "endIndex": 16, "textRun": { "content": "Intro plus ten!\n" } }] } },
              {
                "startIndex": 16,
                "endIndex": 30,
                "table": {
                  "tableRows": [
                    { "tableCells": [{ "content": [{ "startIndex": 19, "endIndex": 22, "paragraph": { "elements": [{ "startIndex": 19, "endIndex": 22, "textRun": { "content": "A1\n" } }] } }] }] }
                  ]
                }
              },
              { "startIndex": 30, "endIndex": 35, "paragraph": { "elements": [{ "startIndex": 30, "endIndex": 35, "textRun": { "content": "Tail\n" } }] } }
            ]
          }
        }"#;
        let old_doc: GoogleDocument = serde_json::from_str(old_doc_json).unwrap();
        let fresh_doc: GoogleDocument = serde_json::from_str(fresh_doc_json).unwrap();
        let old_tab = &ParsedDocument::from_google_doc(&old_doc).tabs[0];
        let fresh_tab = &ParsedDocument::from_google_doc(&fresh_doc).tabs[0];
        let old_base = extract_editable_paragraphs(old_tab);
        let fresh_base = extract_editable_paragraphs(fresh_tab);

        let ops = vec![
            TableStructuralOp::InsertRowBelow {
                table_start_index: 6,
                row_index: 0,
                col_index: 0,
            },
            TableStructuralOp::InsertTable {
                index: 24,
                rows: 2,
                cols: 2,
            },
        ];
        let updated = reanchor_table_ops_to_tab(&old_base, &fresh_base, &ops, fresh_tab);
        assert_eq!(
            updated[0],
            TableStructuralOp::InsertRowBelow {
                table_start_index: 16,
                row_index: 0,
                col_index: 0,
            }
        );
        assert_eq!(
            updated[1],
            TableStructuralOp::InsertTable {
                index: 34, // 24 + 10 = 34, clamped <= fresh_segment_end - 1 (35 - 1 = 34)
                rows: 2,
                cols: 2,
            }
        );
    }
}
