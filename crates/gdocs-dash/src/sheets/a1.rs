//! Google Sheets A1 notation helpers and automatic relative formula reference shifting.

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

/// Shift relative A1 cell references in a Google Sheets formula by `(row_delta, col_delta)`.
///
/// - Respects absolute anchors (`$A$1`, `$A1`, `A$1`).
/// - Handles cell ranges (`A1:C10`) and sheet-qualified refs (`'Summary'!B2`).
/// - Leaves quoted string literals (`"A1"`) and function names (`LOG10(A1)`) untouched.
pub fn shift_formula_references(formula: &str, row_delta: isize, col_delta: isize) -> String {
    if !formula.starts_with('=') || (row_delta == 0 && col_delta == 0) {
        return formula.to_string();
    }

    // Split formula into string-literal chunks vs code chunks so we never mutate inside "..."
    let mut out = String::with_capacity(formula.len() + 8);
    let mut chars = formula.char_indices().peekable();
    let mut code_start = 0usize;

    while let Some((idx, ch)) = chars.next() {
        if ch == '"' {
            // Flush preceding code chunk
            if idx > code_start {
                out.push_str(&shift_code_chunk(
                    &formula[code_start..idx],
                    row_delta,
                    col_delta,
                ));
            }
            // Copy string literal verbatim (handling doubled "" escapes)
            let lit_start = idx;
            let mut lit_end = formula.len();
            while let Some((j, c2)) = chars.next() {
                if c2 == '"' {
                    if let Some(&(_, '"')) = chars.peek() {
                        chars.next();
                        continue;
                    }
                    lit_end = j + 1;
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
    let re = REF_RE.get_or_init(|| {
        // Match optional `$` + 1..=3 letters + optional `$` + 1..=7 digits not preceded by identifier char
        Regex::new(r"(\$?)([A-Za-z]{1,3})(\$?)([1-9][0-9]{0,6})").unwrap()
    });

    let bytes = chunk.as_bytes();
    let mut out = String::with_capacity(chunk.len());
    let mut last = 0usize;

    for caps in re.captures_iter(chunk) {
        let m = caps.get(0).unwrap();
        let start = m.start();
        let end = m.end();

        // Skip if preceded by alphanumeric or underscore (e.g., function name `LOG10` or identifier `VAR_A1`)
        let prev_is_ident =
            start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        // Skip if followed by `(` (function call like `A1(`) or alphanumeric/underscore
        let next_is_ident_or_call = end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'(');

        if prev_is_ident || next_is_ident_or_call {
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
            // Beyond Sheets ZZZ limit
            continue;
        }

        let new_col = if col_abs.is_empty() {
            (col_idx as isize + col_delta).max(0) as usize
        } else {
            col_idx
        };
        let new_row = if row_abs.is_empty() {
            (row_1based as isize - 1 + row_delta).max(0) as usize + 1
        } else {
            row_1based
        };

        out.push_str(&chunk[last..start]);
        out.push_str(col_abs);
        out.push_str(&col_index_to_letters(new_col));
        out.push_str(row_abs);
        out.push_str(&new_row.to_string());
        last = end;
    }

    out.push_str(&chunk[last..]);
    out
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
    fn formula_shifting_respects_anchors_strings_and_functions() {
        assert_eq!(
            shift_formula_references("=SUM(B2:B10)+$A$1+$C2+D$4", 2, 1),
            "=SUM(C4:C12)+$A$1+$C4+E$4"
        );
        assert_eq!(
            shift_formula_references(r#"=IF(A1>0, "A1 ok", LOG10(B2))"#, 1, 2),
            r#"=IF(C2>0, "A1 ok", LOG10(D3))"#
        );
        assert_eq!(
            shift_formula_references("='Summary'!A2*B2", 3, 0),
            "='Summary'!A5*B5"
        );
    }
}
