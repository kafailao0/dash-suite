use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::backend::{ChecklistSyncStep, CreateNoteRequest};
use crate::model::{Note, NoteColor, NoteKind};

/// Extract a Google Keep note ID from either a raw ID or a full/partial Google Keep URL
/// (e.g. `https://keep.google.com/#NOTE/<id>`, `https://keep.google.com/u/0/#NOTE/<id>`,
/// `https://keep.google.com/#LIST/<id>`, `#NOTE/<id>`, `#LIST/<id>`).
pub fn parse_note_id_or_url(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let upper = trimmed.to_ascii_uppercase();
    let extracted = if let Some(idx) = upper.find("#NOTE/") {
        &trimmed[idx + "#NOTE/".len()..]
    } else if let Some(idx) = upper.find("#LIST/") {
        &trimmed[idx + "#LIST/".len()..]
    } else if upper.starts_with("NOTE/") {
        &trimmed["NOTE/".len()..]
    } else if upper.starts_with("LIST/") {
        &trimmed["LIST/".len()..]
    } else {
        trimmed
    };

    let without_query = extracted.split(['?', '#']).next().unwrap_or(extracted);
    without_query.trim_matches('/').trim().to_string()
}

/// Unescape Google Keep-escaped Markdown punctuation (`\-`, `\[`, `\]`, `\*`, `\_`,
/// `\+`, `\#`, `\.`, `\(`, `\)`, `\\`, `` \` ``, `\>`, `\!`) without mangling regular text.
pub fn unescape_keep_markdown(input: &str) -> String {
    if !input.contains('\\') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next) = chars.peek() {
                if matches!(
                    next,
                    '-' | '['
                        | ']'
                        | '*'
                        | '_'
                        | '+'
                        | '#'
                        | '.'
                        | '('
                        | ')'
                        | '\\'
                        | '`'
                        | '>'
                        | '!'
                ) {
                    chars.next();
                    out.push(next);
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

/// Read a local `.md` file and construct a [`CreateNoteRequest`] ready for `backend.create`.
///
/// - Uses the first H1 heading (`# Title`) as the title, falling back to the filename stem.
/// - Detects a checklist when there is at least one non-empty body line and every non-empty
///   body line is a Markdown task item (`- [ ]` / `- [x]` / `* [ ]` / `* [x]`); otherwise
///   imports as a regular text note.
pub fn import_markdown_file(path: &Path) -> Result<CreateNoteRequest> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read markdown file {}", path.display()))?;
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let mut title = String::new();
    let mut content_start = 0usize;

    if let Some(first_non_empty) = lines.iter().position(|l| !l.trim().is_empty()) {
        let first = lines[first_non_empty];
        if let Some(rest) = first.strip_prefix("# ") {
            title = rest.trim().to_string();
            content_start = first_non_empty + 1;
            if content_start < lines.len() && lines[content_start].trim().is_empty() {
                content_start += 1;
            }
        } else if first.trim() == "#" {
            content_start = first_non_empty + 1;
            if content_start < lines.len() && lines[content_start].trim().is_empty() {
                content_start += 1;
            }
        }
    }

    if title.is_empty() {
        title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_string();
    }

    let remaining = if content_start <= lines.len() {
        &lines[content_start..]
    } else {
        &[]
    };

    let non_empty: Vec<&str> = remaining
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();

    let all_checklist = !non_empty.is_empty()
        && non_empty
            .iter()
            .all(|line| parse_checklist_line(line).is_some());

    if all_checklist {
        let items: Vec<(String, bool)> = non_empty
            .into_iter()
            .filter_map(parse_checklist_line)
            .filter(|(text, _)| !text.is_empty())
            .collect();
        Ok(CreateNoteRequest {
            title,
            kind: NoteKind::Checklist,
            body: String::new(),
            items,
            pinned: false,
            color: NoteColor::Default,
            labels: Vec::new(),
        })
    } else {
        let mut body = remaining.join("\n");
        while body.ends_with('\n') {
            body.pop();
        }
        Ok(CreateNoteRequest {
            title,
            kind: NoteKind::Note,
            body,
            items: Vec::new(),
            pinned: false,
            color: NoteColor::Default,
            labels: Vec::new(),
        })
    }
}

/// Parsed result of a user's `$EDITOR` Markdown buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditedNote {
    pub title: String,
    pub body: String,
    pub items: Vec<(String, bool)>,
}

/// Export a [`Note`] into pure human-readable Markdown for `$EDITOR` editing
/// (no YAML frontmatter and no hidden item IDs).
pub fn export_note_to_markdown(note: &Note) -> String {
    let mut out = String::new();
    out.push_str("# ");
    out.push_str(&note.title);
    out.push_str("\n\n");

    match note.kind {
        NoteKind::Checklist => {
            for item in &note.items {
                let mark = if item.checked { 'x' } else { ' ' };
                out.push_str(&format!("- [{mark}] {}\n", item.text));
            }
        }
        NoteKind::Note => {
            if !note.body.is_empty() {
                out.push_str(&note.body);
                if !note.body.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }

    out
}

/// Parse an edited pure-Markdown buffer back into an [`EditedNote`].
pub fn parse_edited_markdown(raw: &str, kind: NoteKind) -> EditedNote {
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let mut title = String::new();
    let mut content_start = 0usize;

    // Locate first non-empty line to check for `# Title`
    if let Some(first_non_empty) = lines.iter().position(|l| !l.trim().is_empty()) {
        let first = lines[first_non_empty];
        if let Some(rest) = first.strip_prefix("# ") {
            title = rest.trim().to_string();
            content_start = first_non_empty + 1;
            if content_start < lines.len() && lines[content_start].trim().is_empty() {
                content_start += 1;
            }
        } else if first.trim() == "#" {
            title = String::new();
            content_start = first_non_empty + 1;
            if content_start < lines.len() && lines[content_start].trim().is_empty() {
                content_start += 1;
            }
        }
    }

    let remaining = if content_start <= lines.len() {
        &lines[content_start..]
    } else {
        &[]
    };

    match kind {
        NoteKind::Note => {
            let mut body = remaining.join("\n");
            while body.ends_with('\n') {
                body.pop();
            }
            EditedNote {
                title,
                body,
                items: Vec::new(),
            }
        }
        NoteKind::Checklist => {
            let mut items = Vec::new();
            for line in remaining {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some((text, checked)) = parse_checklist_line(trimmed) {
                    if !text.is_empty() {
                        items.push((text, checked));
                    }
                } else if let Some(rest) = trimmed
                    .strip_prefix("- ")
                    .or_else(|| trimmed.strip_prefix("* "))
                {
                    let text = rest.trim();
                    if !text.is_empty() {
                        items.push((text.to_string(), false));
                    }
                } else {
                    items.push((trimmed.to_string(), false));
                }
            }
            EditedNote {
                title,
                body: String::new(),
                items,
            }
        }
    }
}

/// Deterministically reconcile an edited checklist against the original [`Note`],
/// emitting minimal [`ChecklistSyncStep`] operations.
///
/// Strategy:
/// 1. Match unchanged text items first (preferring exact `(text, checked)` matches
///    before text-only matches so duplicates avoid spurious check toggles).
/// 2. Pair remaining unmatched items as in-place text edits within monotone anchor
///    segments (positional pairing between LIS-ordered anchors).
/// 3. Emit steps in an order guaranteed to converge identically on both local and
///    remote backends (even when newly added items receive server-assigned IDs):
///    `UpdateTitle` -> `RemoveItems` -> `UpdateItem` -> `SetItemsChecked` ->
///    `ReorderItems` (only if kept items changed relative order) -> `AddItem`
///    (in ascending target index order).
pub fn diff_checklist(original: &Note, edited: &EditedNote) -> Vec<ChecklistSyncStep> {
    let orig = &original.items;
    let edit = &edited.items;
    let orig_len = orig.len();
    let edit_len = edit.len();

    let mut orig_to_edit: Vec<Option<usize>> = vec![None; orig_len];
    let mut edit_to_orig: Vec<Option<usize>> = vec![None; edit_len];

    // Pass 1a: Exact (text, checked) match
    for (e_idx, (e_text, e_checked)) in edit.iter().enumerate() {
        if let Some(o_idx) = orig.iter().enumerate().position(|(idx, item)| {
            orig_to_edit[idx].is_none() && item.text == *e_text && item.checked == *e_checked
        }) {
            orig_to_edit[o_idx] = Some(e_idx);
            edit_to_orig[e_idx] = Some(o_idx);
        }
    }

    // Pass 1b: Exact text match (checked state toggled)
    for (e_idx, (e_text, _)) in edit.iter().enumerate() {
        if edit_to_orig[e_idx].is_some() {
            continue;
        }
        if let Some(o_idx) = orig
            .iter()
            .enumerate()
            .position(|(idx, item)| orig_to_edit[idx].is_none() && item.text == *e_text)
        {
            orig_to_edit[o_idx] = Some(e_idx);
            edit_to_orig[e_idx] = Some(o_idx);
        }
    }

    // Pass 2: In-place text edits paired positionally within monotone anchor segments.
    // Anchors are the Longest Increasing Subsequence of matched `(e_idx, o_idx)` pairs.
    let matched_pairs: Vec<(usize, usize)> = edit_to_orig
        .iter()
        .enumerate()
        .filter_map(|(e_idx, maybe_o)| maybe_o.map(|o_idx| (e_idx, o_idx)))
        .collect();
    let anchors = longest_increasing_anchors(&matched_pairs);

    let mut prev_e = 0usize;
    let mut prev_o = 0usize;
    let mut segments: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(anchors.len() + 1);
    for &(ae, ao) in &anchors {
        segments.push((prev_e, ae, prev_o, ao));
        prev_e = ae + 1;
        prev_o = ao + 1;
    }
    segments.push((prev_e, edit_len, prev_o, orig_len));

    for (e_start, e_end, o_start, o_end) in segments {
        let unmatched_e: Vec<usize> = (e_start..e_end)
            .filter(|&e| edit_to_orig[e].is_none())
            .collect();
        let unmatched_o: Vec<usize> = (o_start..o_end)
            .filter(|&o| orig_to_edit[o].is_none())
            .collect();
        for (&e_idx, &o_idx) in unmatched_e.iter().zip(unmatched_o.iter()) {
            orig_to_edit[o_idx] = Some(e_idx);
            edit_to_orig[e_idx] = Some(o_idx);
        }
    }

    let mut steps = Vec::new();

    // 1. Title update
    if edited.title != original.title {
        steps.push(ChecklistSyncStep::UpdateTitle(edited.title.clone()));
    }

    // 2. Removed items
    let removed_ids: Vec<String> = orig
        .iter()
        .enumerate()
        .filter(|(o_idx, _)| orig_to_edit[*o_idx].is_none())
        .map(|(_, item)| item.id.clone())
        .collect();
    if !removed_ids.is_empty() {
        steps.push(ChecklistSyncStep::RemoveItems(removed_ids));
    }

    // 3. In-place text updates
    for (e_idx, (e_text, _)) in edit.iter().enumerate() {
        if let Some(o_idx) = edit_to_orig[e_idx] {
            if orig[o_idx].text != *e_text {
                steps.push(ChecklistSyncStep::UpdateItem {
                    item_id: orig[o_idx].id.clone(),
                    text: e_text.clone(),
                });
            }
        }
    }

    // 4. Checked-state updates
    let checked_updates: Vec<(String, bool)> = edit
        .iter()
        .enumerate()
        .filter_map(|(e_idx, (_, e_checked))| {
            let o_idx = edit_to_orig[e_idx]?;
            if orig[o_idx].checked != *e_checked {
                Some((orig[o_idx].id.clone(), *e_checked))
            } else {
                None
            }
        })
        .collect();
    if !checked_updates.is_empty() {
        steps.push(ChecklistSyncStep::SetItemsChecked(checked_updates));
    }

    // 5. Reorder kept items only if their relative order changed
    let kept_original_order: Vec<&str> = orig
        .iter()
        .enumerate()
        .filter(|(o_idx, _)| orig_to_edit[*o_idx].is_some())
        .map(|(_, item)| item.id.as_str())
        .collect();
    let kept_target_order: Vec<String> = edit_to_orig
        .iter()
        .filter_map(|maybe_o| maybe_o.map(|o_idx| orig[o_idx].id.clone()))
        .collect();
    let kept_target_refs: Vec<&str> = kept_target_order.iter().map(String::as_str).collect();
    if kept_original_order != kept_target_refs {
        steps.push(ChecklistSyncStep::ReorderItems(kept_target_order));
    }

    // 6. Newly added items inserted in ascending final index order
    for (e_idx, (e_text, e_checked)) in edit.iter().enumerate() {
        if edit_to_orig[e_idx].is_none() {
            steps.push(ChecklistSyncStep::AddItem {
                text: e_text.clone(),
                checked: *e_checked,
                index: Some(e_idx),
            });
        }
    }

    steps
}

fn parse_checklist_line(trimmed: &str) -> Option<(String, bool)> {
    for (prefix, checked) in [
        ("- [ ] ", false),
        ("- [x] ", true),
        ("- [X] ", true),
        ("* [ ] ", false),
        ("* [x] ", true),
        ("* [X] ", true),
        ("- [ ]", false),
        ("- [x]", true),
        ("- [X]", true),
        ("* [ ]", false),
        ("* [x]", true),
        ("* [X]", true),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some((rest.trim().to_string(), checked));
        }
    }
    None
}

/// Compute a deterministic Longest Increasing Subsequence over `o_idx` for pairs
/// already ordered by `e_idx`.
fn longest_increasing_anchors(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let n = pairs.len();
    if n == 0 {
        return Vec::new();
    }
    let mut dp = vec![1usize; n];
    let mut prev: Vec<Option<usize>> = vec![None; n];
    let mut best_len = 1usize;
    let mut best_end = 0usize;

    for i in 0..n {
        for j in 0..i {
            if pairs[j].1 < pairs[i].1 && dp[j] + 1 > dp[i] {
                dp[i] = dp[j] + 1;
                prev[i] = Some(j);
            }
        }
        if dp[i] > best_len {
            best_len = dp[i];
            best_end = i;
        }
    }

    let mut result = Vec::with_capacity(best_len);
    let mut cur = Some(best_end);
    while let Some(idx) = cur {
        result.push(pairs[idx]);
        cur = prev[idx];
    }
    result.reverse();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChecklistItem, NoteColor};
    use chrono::DateTime;
    use std::collections::{HashMap, HashSet};

    fn make_checklist(title: &str, items: &[(&str, &str, bool)]) -> Note {
        let ts = DateTime::from_timestamp(1_735_000_000, 0).unwrap();
        Note {
            id: "cl-1".to_string(),
            title: title.to_string(),
            kind: NoteKind::Checklist,
            body: String::new(),
            items: items
                .iter()
                .map(|(id, text, checked)| ChecklistItem {
                    id: (*id).to_string(),
                    text: (*text).to_string(),
                    checked: *checked,
                })
                .collect(),
            pinned: false,
            archived: false,
            trashed: false,
            color: NoteColor::Default,
            labels: Vec::new(),
            attachments: Vec::new(),
            created_at: ts,
            updated_at: ts,
        }
    }

    /// Pure simulator for applying `ChecklistSyncStep`s with opaque server-assigned IDs.
    fn simulate_steps(
        original: &Note,
        steps: &[ChecklistSyncStep],
    ) -> (String, Vec<(String, bool)>) {
        let mut title = original.title.clone();
        let mut items = original.items.clone();
        let mut next_server_id = 100usize;

        for step in steps {
            match step {
                ChecklistSyncStep::UpdateTitle(t) => title = t.clone(),
                ChecklistSyncStep::RemoveItems(ids) => {
                    let set: HashSet<&str> = ids.iter().map(String::as_str).collect();
                    items.retain(|it| !set.contains(it.id.as_str()));
                }
                ChecklistSyncStep::UpdateItem { item_id, text } => {
                    let item = items
                        .iter_mut()
                        .find(|it| it.id == *item_id)
                        .expect("UpdateItem id must exist");
                    item.text = text.clone();
                }
                ChecklistSyncStep::SetItemsChecked(updates) => {
                    let map: HashMap<&str, bool> =
                        updates.iter().map(|(id, c)| (id.as_str(), *c)).collect();
                    for item in &mut items {
                        if let Some(&c) = map.get(item.id.as_str()) {
                            item.checked = c;
                        }
                    }
                }
                ChecklistSyncStep::ReorderItems(order) => {
                    let mut by_id: HashMap<String, ChecklistItem> =
                        items.drain(..).map(|it| (it.id.clone(), it)).collect();
                    for id in order {
                        items.push(by_id.remove(id).expect("ReorderItems id must exist"));
                    }
                    assert!(by_id.is_empty(), "ReorderItems must cover all kept items");
                }
                ChecklistSyncStep::AddItem {
                    text,
                    checked,
                    index,
                } => {
                    next_server_id += 1;
                    let pos = index.map_or(items.len(), |i| i.min(items.len()));
                    items.insert(
                        pos,
                        ChecklistItem {
                            id: format!("srv-{next_server_id}"),
                            text: text.clone(),
                            checked: *checked,
                        },
                    );
                }
            }
        }

        let final_items = items.into_iter().map(|it| (it.text, it.checked)).collect();
        (title, final_items)
    }

    #[test]
    fn export_and_parse_round_trip_for_note_and_checklist() {
        let note = Note {
            id: "n1".to_string(),
            title: "Meeting Notes".to_string(),
            kind: NoteKind::Note,
            body: "Line one\n\nLine two".to_string(),
            items: Vec::new(),
            pinned: false,
            archived: false,
            trashed: false,
            color: NoteColor::Default,
            labels: Vec::new(),
            attachments: Vec::new(),
            created_at: DateTime::from_timestamp(1_735_000_000, 0).unwrap(),
            updated_at: DateTime::from_timestamp(1_735_000_000, 0).unwrap(),
        };
        let exported = export_note_to_markdown(&note);
        assert_eq!(exported, "# Meeting Notes\n\nLine one\n\nLine two\n");
        let parsed = parse_edited_markdown(&exported, NoteKind::Note);
        assert_eq!(parsed.title, "Meeting Notes");
        assert_eq!(parsed.body, "Line one\n\nLine two");

        let cl = make_checklist("Todo", &[("i1", "Alpha", false), ("i2", "Beta", true)]);
        let cl_md = export_note_to_markdown(&cl);
        assert_eq!(cl_md, "# Todo\n\n- [ ] Alpha\n- [x] Beta\n");
        assert!(!cl_md.contains("<!--"));
        let cl_parsed = parse_edited_markdown(&cl_md, NoteKind::Checklist);
        assert_eq!(cl_parsed.title, "Todo");
        assert_eq!(
            cl_parsed.items,
            vec![("Alpha".to_string(), false), ("Beta".to_string(), true)]
        );
    }

    #[test]
    fn diff_checklist_individual_operations_are_minimal() {
        let orig = make_checklist(
            "Shop",
            &[
                ("a", "Milk", false),
                ("b", "Eggs", false),
                ("c", "Bread", true),
            ],
        );

        // No-op
        let noop = EditedNote {
            title: "Shop".into(),
            body: String::new(),
            items: vec![
                ("Milk".into(), false),
                ("Eggs".into(), false),
                ("Bread".into(), true),
            ],
        };
        assert!(diff_checklist(&orig, &noop).is_empty());

        // Title change only
        let mut title_only = noop.clone();
        title_only.title = "Groceries".into();
        assert_eq!(
            diff_checklist(&orig, &title_only),
            vec![ChecklistSyncStep::UpdateTitle("Groceries".into())]
        );

        // Toggle check only
        let mut toggle = noop.clone();
        toggle.items[1].1 = true;
        assert_eq!(
            diff_checklist(&orig, &toggle),
            vec![ChecklistSyncStep::SetItemsChecked(vec![("b".into(), true)])]
        );

        // Edit text in place only
        let mut edit_text = noop.clone();
        edit_text.items[1].0 = "Organic Eggs".into();
        assert_eq!(
            diff_checklist(&orig, &edit_text),
            vec![ChecklistSyncStep::UpdateItem {
                item_id: "b".into(),
                text: "Organic Eggs".into(),
            }]
        );

        // Add item at middle index
        let mut add = noop.clone();
        add.items.insert(1, ("Butter".into(), false));
        assert_eq!(
            diff_checklist(&orig, &add),
            vec![ChecklistSyncStep::AddItem {
                text: "Butter".into(),
                checked: false,
                index: Some(1),
            }]
        );

        // Remove item
        let mut remove = noop.clone();
        remove.items.remove(0);
        assert_eq!(
            diff_checklist(&orig, &remove),
            vec![ChecklistSyncStep::RemoveItems(vec!["a".into()])]
        );

        // Reorder items only
        let reorder = EditedNote {
            title: "Shop".into(),
            body: String::new(),
            items: vec![
                ("Bread".into(), true),
                ("Milk".into(), false),
                ("Eggs".into(), false),
            ],
        };
        assert_eq!(
            diff_checklist(&orig, &reorder),
            vec![ChecklistSyncStep::ReorderItems(vec![
                "c".into(),
                "a".into(),
                "b".into(),
            ])]
        );
    }

    #[test]
    fn diff_checklist_combined_edits_reconcile_identically() {
        let orig = make_checklist(
            "Sprint",
            &[
                ("1", "Spec", true),
                ("2", "Drop me", false),
                ("3", "Build", false),
                ("4", "Ship", false),
                ("5", "Verify", false),
            ],
        );

        let edited = EditedNote {
            title: "Sprint v2".into(),
            body: String::new(),
            items: vec![
                ("Kickoff".into(), true),
                ("Ship".into(), true),
                ("Spec".into(), true),
                ("Build backend".into(), false),
                ("Retro".into(), false),
            ],
        };

        let steps = diff_checklist(&orig, &edited);
        assert!(!steps.is_empty());
        let (final_title, final_items) = simulate_steps(&orig, &steps);
        assert_eq!(final_title, edited.title);
        assert_eq!(final_items, edited.items);
    }

    #[test]
    fn diff_checklist_handles_duplicate_texts_and_full_replacement() {
        let orig = make_checklist(
            "Dupes",
            &[
                ("1", "Water", false),
                ("2", "Water", true),
                ("3", "Tea", false),
            ],
        );

        // Swap the two duplicate Water items' checked states + add a third
        let edited = EditedNote {
            title: "Dupes".into(),
            body: String::new(),
            items: vec![
                ("Water".into(), true),
                ("Water".into(), false),
                ("Water".into(), false),
                ("Tea".into(), true),
            ],
        };
        let steps = diff_checklist(&orig, &edited);
        let (final_title, final_items) = simulate_steps(&orig, &steps);
        assert_eq!(final_title, edited.title);
        assert_eq!(final_items, edited.items);

        // Empty checklist -> populated
        let empty = make_checklist("New", &[]);
        let populated = EditedNote {
            title: "New".into(),
            body: String::new(),
            items: vec![("First".into(), false), ("Second".into(), true)],
        };
        let add_steps = diff_checklist(&empty, &populated);
        assert_eq!(add_steps.len(), 2);
        let (_, res) = simulate_steps(&empty, &add_steps);
        assert_eq!(res, populated.items);

        // Populated -> empty
        let cleared = EditedNote {
            title: "Dupes".into(),
            body: String::new(),
            items: Vec::new(),
        };
        let clear_steps = diff_checklist(&orig, &cleared);
        assert_eq!(
            clear_steps,
            vec![ChecklistSyncStep::RemoveItems(vec![
                "1".into(),
                "2".into(),
                "3".into(),
            ])]
        );
        let (_, res) = simulate_steps(&orig, &clear_steps);
        assert!(res.is_empty());
    }

    #[test]
    fn parse_note_id_or_url_extracts_id_from_urls_and_fragments() {
        assert_eq!(parse_note_id_or_url("abc_123-XYZ"), "abc_123-XYZ");
        assert_eq!(
            parse_note_id_or_url("https://keep.google.com/#NOTE/1a2b3c4d"),
            "1a2b3c4d"
        );
        assert_eq!(
            parse_note_id_or_url("https://keep.google.com/u/0/#NOTE/1a2b3c4d?hl=en"),
            "1a2b3c4d"
        );
        assert_eq!(
            parse_note_id_or_url("https://keep.google.com/#LIST/list_99/"),
            "list_99"
        );
        assert_eq!(parse_note_id_or_url("#NOTE/frag-1"), "frag-1");
        assert_eq!(parse_note_id_or_url("#LIST/frag-2/"), "frag-2");
        assert_eq!(
            parse_note_id_or_url("  https://keep.google.com/u/1/#list/lower-id  "),
            "lower-id"
        );
    }

    #[test]
    fn unescape_keep_markdown_unescapes_punctuation_and_preserves_regular_text() {
        assert_eq!(
            unescape_keep_markdown(r"\- \[item\] \*bold\* \_em\_ \+1 \#tag 1\. \(x\) \`c\` \>q \!"),
            "- [item] *bold* _em_ +1 #tag 1. (x) `c` >q !"
        );
        assert_eq!(unescape_keep_markdown(r"a\\b"), r"a\b");
        assert_eq!(
            unescape_keep_markdown(r"Regular text with C:\Users\demo and 中文"),
            r"Regular text with C:\Users\demo and 中文"
        );
        assert_eq!(unescape_keep_markdown("plain text"), "plain text");
    }

    #[test]
    fn import_markdown_file_handles_text_checklist_and_stem_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "keep_dash_import_test_{}_{}",
            std::process::id(),
            rand::Rng::gen::<u32>(&mut rand::thread_rng())
        ));
        fs::create_dir_all(&dir).unwrap();

        let text_path = dir.join("meeting.md");
        fs::write(
            &text_path,
            "# Sprint Sync\n\nAgenda item 1\n\n- Regular bullet\n",
        )
        .unwrap();
        let text_req = import_markdown_file(&text_path).unwrap();
        assert_eq!(text_req.title, "Sprint Sync");
        assert_eq!(text_req.kind, NoteKind::Note);
        assert_eq!(text_req.body, "Agenda item 1\n\n- Regular bullet");
        assert!(text_req.items.is_empty());

        let list_path = dir.join("groceries.md");
        fs::write(&list_path, "# Groceries\n\n- [ ] Milk\n- [x] Bread\n").unwrap();
        let list_req = import_markdown_file(&list_path).unwrap();
        assert_eq!(list_req.title, "Groceries");
        assert_eq!(list_req.kind, NoteKind::Checklist);
        assert!(list_req.body.is_empty());
        assert_eq!(
            list_req.items,
            vec![("Milk".to_string(), false), ("Bread".to_string(), true)]
        );

        let stem_path = dir.join("quick-ideas.md");
        fs::write(&stem_path, "No heading here\nSecond line\n").unwrap();
        let stem_req = import_markdown_file(&stem_path).unwrap();
        assert_eq!(stem_req.title, "quick-ideas");
        assert_eq!(stem_req.kind, NoteKind::Note);
        assert_eq!(stem_req.body, "No heading here\nSecond line");

        let _ = fs::remove_dir_all(&dir);
    }
}
