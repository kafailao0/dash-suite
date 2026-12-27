//! Google Sheets A1 notation helpers, Go-To parser, RFC4180 TSV codec, and exact relative
//! formula reference shifting (with `#REF!` underflow and quoted-sheet/string protection).

use regex::Regex;
use std::sync::OnceLock;

/// Convert a 0-based column index into A1 letters (`0 -> "A"`, `25 -> "Z"`, `26 -> "AA"`).
pub fn col_index_to_letters(mut col: usize) -> String {
    let mut chars = Vec::new();
    loop {
        let rem = col % 26;
        chars.push((b'A' + rem as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    chars.reverse();
    chars.into_iter().collect()
}

/// Convert A1 column letters (`"A"`, `"AA"`) into a 0-based column index.
pub fn letters_to_col_index(letters: &str) -> Option<usize> {
    if letters.is_empty() || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut acc: usize = 0;
    for ch in letters.chars() {
        let v = (ch.to_ascii_uppercase() as u8 - b'A') as usize + 1;
        acc = acc.checked_mul(26)?.checked_add(v)?;
    }
    Some(acc - 1)
}

/// Format a 0-based `(row, col)` as A1 notation (e.g., `(0, 0) -> "A1"`, `(3, 1) -> "B4"`).
pub fn format_cell_a1(row: usize, col: usize) -> String {
    format!("{}{}", col_index_to_letters(col), row + 1)
}

/// Parse a single A1 cell address like `"C34"` or `"$B$2"` into 0-based `(row, col)`.
pub fn parse_cell_a1(token: &str) -> Option<(usize, usize)> {
    let s = token.trim().replace('$', "");
    let letter_len = s.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if letter_len == 0 || letter_len > 3 || letter_len == s.len() {
        return None;
    }
    let col = letters_to_col_index(&s[..letter_len])?;
    let row_1based: usize = s[letter_len..].parse().ok()?;
    if row_1based == 0 || col > 18_277 {
        return None;
    }
    Some((row_1based - 1, col))
}

/// Format a qualified range for Google Sheets API v4 (e.g., `'Q1 Budget'!A1:C5`).
pub fn format_sheet_range_a1(
    sheet_title: &str,
    start_row: usize,
    start_col: usize,
    end_row: usize,
    end_col: usize,
) -> String {
    let escaped = sheet_title.replace('\'', "''");
    if start_row == end_row && start_col == end_col {
        format!("'{escaped}'!{}", format_cell_a1(start_row, start_col))
    } else {
        format!(
            "'{escaped}'!{}:{}",
            format_cell_a1(start_row, start_col),
            format_cell_a1(end_row, end_col)
        )
    }
}

/// Target parsed from the `:` Go-To Cell/Range/Tab prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GotoTarget {
    /// Jump to 0-based `(row, col)` (optionally switching to `sheet_idx`).
    Cell {
        sheet_idx: Option<usize>,
        row: usize,
        col: usize,
    },
    /// Jump and select Visual range `(r1, c1)..=(r2, c2)` (optionally switching to `sheet_idx`).
    Range {
        sheet_idx: Option<usize>,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
    },
    /// Jump to 0-based `row` on current column (`:42`).
    Row(usize),
}

/// Parse `:C34`, `:A1:D10`, `:'Tab'!B2`, `:Tab!A1:C5`, or `:42`.
pub fn parse_goto_target(input: &str, sheet_names: &[String]) -> Option<GotoTarget> {
    let raw = input.trim().trim_start_matches(':').trim();
    if raw.is_empty() {
        return None;
    }

    // Pure 1-based row number (`:42`)
    if raw.chars().all(|c| c.is_ascii_digit()) {
        let r1: usize = raw.parse().ok()?;
        if r1 >= 1 {
            return Some(GotoTarget::Row(r1 - 1));
        }
        return None;
    }

    // Split optional sheet prefix before `!` (handling single-quoted `'Tab Name'!B2`)
    let (sheet_idx, addr_part) = if let Some(rest) = raw.strip_prefix('\'') {
        let mut sheet_name = String::new();
        let mut chars = rest.char_indices().peekable();
        let mut bang_after = None;
        while let Some((idx, ch)) = chars.next() {
            if ch == '\'' {
                if let Some(&(_, '\'')) = chars.peek() {
                    chars.next();
                    sheet_name.push('\'');
                } else {
                    bang_after = Some(idx + 1);
                    break;
                }
            } else {
                sheet_name.push(ch);
            }
        }
        let pos = bang_after?;
        let after_quote = rest[pos..].strip_prefix('!')?;
        let idx = find_sheet_idx(&sheet_name, sheet_names)?;
        (Some(idx), after_quote.trim())
    } else if let Some((sname, after)) = raw.split_once('!') {
        let idx = find_sheet_idx(sname.trim(), sheet_names)?;
        (Some(idx), after.trim())
    } else {
        (None, raw)
    };

    if let Some((left, right)) = addr_part.split_once(':') {
        let (r1, c1) = parse_cell_a1(left)?;
        let (r2, c2) = parse_cell_a1(right)?;
        return Some(GotoTarget::Range {
            sheet_idx,
            r1: r1.min(r2),
            c1: c1.min(c2),
            r2: r1.max(r2),
            c2: c1.max(c2),
        });
    }

    let (row, col) = parse_cell_a1(addr_part)?;
    Some(GotoTarget::Cell {
        sheet_idx,
        row,
        col,
    })
}

fn find_sheet_idx(query: &str, sheet_names: &[String]) -> Option<usize> {
    let ql = query.to_ascii_lowercase();
    sheet_names
        .iter()
        .position(|s| s.to_ascii_lowercase() == ql)
        .or_else(|| {
            sheet_names
                .iter()
                .position(|s| s.to_ascii_lowercase().starts_with(&ql))
        })
}

/// Shift relative A1 cell references in a Google Sheets formula by `(row_delta, col_delta)`.
///
/// - Respects absolute anchors (`$A$1`, `$A1`, `A$1`).
/// - Skips `"..."` double-quoted string literals (`""` escapes), `'...'` single-quoted sheet names
///   (`'Q1'!B2`, `'A1 Sheet'!B2`), and unquoted sheet prefixes before `!` (`Q1!A1`).
/// - Skips function names (`LOG10(A1)`), member tokens (`.`), and identifier prefixes/suffixes.
/// - Emits `#REF!` on negative row/col underflow instead of silently clamping to `A1`.
pub fn shift_formula_references(formula: &str, row_delta: isize, col_delta: isize) -> String {
    if !formula.starts_with('=') || (row_delta == 0 && col_delta == 0) {
        return formula.to_string();
    }

    // Split formula into verbatim quoted chunks (`"..."` and `'...'`) vs code chunks
    let mut out = String::with_capacity(formula.len() + 8);
    let mut chars = formula.char_indices().peekable();
    let mut code_start = 0usize;

    while let Some((idx, ch)) = chars.next() {
        if ch == '"' || ch == '\'' {
            if idx > code_start {
                out.push_str(&shift_code_chunk(
                    &formula[code_start..idx],
                    row_delta,
                    col_delta,
                ));
            }
            let quote = ch;
            let lit_start = idx;
            let mut lit_end = formula.len();
            while let Some((j, c2)) = chars.next() {
                if c2 == quote {
                    if let Some(&(_, c3)) = chars.peek() {
                        if c3 == quote {
                            chars.next();
                            continue;
                        }
                    }
                    lit_end = j + quote.len_utf8();
                    break;
                }
            }
            out.push_str(&formula[lit_start..lit_end]);
            code_start = lit_end;
        }
    }

    if code_start < formula.len() {
        out.push_str(&shift_code_chunk(
            &formula[code_start..],
            row_delta,
            col_delta,
        ));
    }

    out
}

fn shift_code_chunk(chunk: &str, row_delta: isize, col_delta: isize) -> String {
    static REF_RE: OnceLock<Regex> = OnceLock::new();
    let re =
        REF_RE.get_or_init(|| Regex::new(r"(\$?)([A-Za-z]{1,3})(\$?)([1-9][0-9]{0,6})").unwrap());

    let bytes = chunk.as_bytes();
    let mut out = String::with_capacity(chunk.len());
    let mut last = 0usize;

    for caps in re.captures_iter(chunk) {
        let m = caps.get(0).unwrap();
        let start = m.start();
        let end = m.end();

        // Skip if preceded by identifier char or `.`
        let prev_is_ident = start > 0
            && (bytes[start - 1].is_ascii_alphanumeric()
                || bytes[start - 1] == b'_'
                || bytes[start - 1] == b'.');
        // Skip if followed by `(` (function), `.` (field), `!` (unquoted sheet prefix `Q1!A1`),
        // or identifier char
        let next_is_non_ref = end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric()
                || bytes[end] == b'_'
                || bytes[end] == b'('
                || bytes[end] == b'.'
                || bytes[end] == b'!');

        if prev_is_ident || next_is_non_ref {
            continue;
        }

        let col_abs = &caps[1];
        let col_letters = &caps[2];
        let row_abs = &caps[3];
        let row_digits = &caps[4];

        let Some(col_idx) = letters_to_col_index(col_letters) else {
            continue;
        };
        let Ok(row_1based) = row_digits.parse::<usize>() else {
            continue;
        };
        if col_idx > 18_277 {
            continue;
        }

        let new_col_signed = if col_abs.is_empty() {
            col_idx as isize + col_delta
        } else {
            col_idx as isize
        };
        let new_row_signed = if row_abs.is_empty() {
            row_1based as isize + row_delta
        } else {
            row_1based as isize
        };

        out.push_str(&chunk[last..start]);
        if new_col_signed < 0 || new_row_signed < 1 || new_col_signed > 18_277 {
            out.push_str("#REF!");
        } else {
            out.push_str(col_abs);
            out.push_str(&col_index_to_letters(new_col_signed as usize));
            out.push_str(row_abs);
            out.push_str(&new_row_signed.to_string());
        }
        last = end;
    }

    out.push_str(&chunk[last..]);
    out
}

// ---------------------------------------------------------------------------
// RFC4180-Quoted TSV Codec (Yank/Paste & `$EDITOR` Bulk Edit)
// ---------------------------------------------------------------------------

/// Encode a 2D matrix into RFC4180-quoted TSV (quoting cells with `\t`, `\n`, `\r`, or `"`).
pub fn encode_tsv_rfc4180(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        if r_idx > 0 {
            out.push('\n');
        }
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push('\t');
            }
            if cell.contains(['\t', '\n', '\r', '"']) {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
    }
    out
}

/// Parse RFC4180-quoted TSV back into a 2D matrix (preserving embedded newlines & tabs inside quotes).
pub fn parse_tsv_rfc4180(input: &str) -> Vec<Vec<String>> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                '\t' => {
                    cur_row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    cur_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut cur_row));
                }
                '\n' => {
                    cur_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut cur_row));
                }
                other => field.push(other),
            }
        }
    }

    if !field.is_empty() || !cur_row.is_empty() {
        cur_row.push(field);
        rows.push(cur_row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn col_letter_conversions_roundtrip() {
        for i in [0, 1, 25, 26, 27, 51, 52, 701, 702] {
            let letters = col_index_to_letters(i);
            assert_eq!(letters_to_col_index(&letters), Some(i));
        }
        assert_eq!(col_index_to_letters(0), "A");
        assert_eq!(col_index_to_letters(26), "AA");
        assert_eq!(col_index_to_letters(701), "ZZ");
    }

    #[test]
    fn formula_shifting_handles_quoted_sheets_unquoted_sheets_strings_and_underflow_ref() {
        assert_eq!(
            shift_formula_references("=SUM(B2:B10)+$A$1+$C2+D$4", 2, 1),
            "=SUM(C4:C12)+$A$1+$C4+E$4"
        );
        assert_eq!(
            shift_formula_references(r#"=IF(A1>0, "A1 ok", LOG10(B2))"#, 1, 2),
            r#"=IF(C2>0, "A1 ok", LOG10(D3))"#
        );
        // Quoted sheet name containing an A1-like token ('A1 Sheet'!B2) and unquoted Q1!A1!
        assert_eq!(
            shift_formula_references("='A1 Sheet'!B2 + Q1!A1", 2, 1),
            "='A1 Sheet'!C4 + Q1!B3"
        );
        // Negative row/col underflow MUST emit #REF!, never clamp!
        assert_eq!(shift_formula_references("=A1+B2", -1, 0), "=#REF!+B1");
        assert_eq!(shift_formula_references("=A2+B2", 0, -1), "=#REF!+A2");
        // Dot member token skipped
        assert_eq!(shift_formula_references("=A1.B2+C3", 1, 0), "=A1.B2+C4");
    }

    #[test]
    fn goto_parser_handles_cell_range_tab_and_row() {
        let tabs = vec!["Overview".into(), "Q1 Budget".into()];
        assert_eq!(
            parse_goto_target(":C34", &tabs),
            Some(GotoTarget::Cell {
                sheet_idx: None,
                row: 33,
                col: 2
            })
        );
        assert_eq!(
            parse_goto_target("A1:D10", &tabs),
            Some(GotoTarget::Range {
                sheet_idx: None,
                r1: 0,
                c1: 0,
                r2: 9,
                c2: 3
            })
        );
        assert_eq!(
            parse_goto_target("'Q1 Budget'!B2", &tabs),
            Some(GotoTarget::Cell {
                sheet_idx: Some(1),
                row: 1,
                col: 1
            })
        );
        assert_eq!(parse_goto_target("42", &tabs), Some(GotoTarget::Row(41)));
    }

    #[test]
    fn rfc4180_tsv_roundtrips_multiline_tabs_and_quotes() {
        let matrix = vec![
            vec![
                "Line 1\nLine 2".into(),
                "Has\tTab".into(),
                "Say \"Hi\"".into(),
            ],
            vec!["Plain".into(), "=SUM(A1:A2)".into(), "".into()],
        ];
        let encoded = encode_tsv_rfc4180(&matrix);
        let decoded = parse_tsv_rfc4180(&encoded);
        assert_eq!(decoded, matrix);
    }
}
