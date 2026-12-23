use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rand::Rng;

use crate::backend::{
    ChecklistSyncStep, CreateNoteRequest, NoteBackend, NoteLockPool, UpdateNoteRequest,
};
use crate::model::{ChecklistItem, Note, NoteColor, NoteKind};

/// Offline-first, zero-setup Markdown backend storing one pure human-readable `.md`
/// file per note inside `notes_dir` with YAML frontmatter and no hidden HTML comments.
#[derive(Debug)]
pub struct MarkdownBackend {
    notes_dir: PathBuf,
    locks: NoteLockPool,
}

impl MarkdownBackend {
    /// Create a backend targeting `notes_dir` (creating the directory lazily on writes).
    pub fn new(notes_dir: PathBuf) -> Self {
        Self {
            notes_dir,
            locks: NoteLockPool::new(),
        }
    }

    pub fn notes_dir(&self) -> &Path {
        &self.notes_dir
    }

    fn note_path(&self, note_id: &str) -> Result<PathBuf> {
        validate_note_id(note_id)?;
        Ok(self.notes_dir.join(format!("{note_id}.md")))
    }

    fn read_note_sync(&self, note_id: &str) -> Result<Note> {
        let path = self.note_path(note_id)?;
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read note {}", path.display()))?;
        parse_note_markdown(&raw, note_id)
    }

    fn write_note_atomic(&self, note: &Note) -> Result<()> {
        fs::create_dir_all(&self.notes_dir).with_context(|| {
            format!(
                "failed to create notes directory {}",
                self.notes_dir.display()
            )
        })?;
        let target = self.note_path(&note.id)?;
        let content = serialize_note_markdown(note);
        let suffix: u64 = rand::thread_rng().gen();
        let tmp = self
            .notes_dir
            .join(format!(".{}.{suffix:016x}.tmp", note.id));
        fs::write(&tmp, content)
            .with_context(|| format!("failed to write temp note file {}", tmp.display()))?;
        fs::rename(&tmp, &target)
            .with_context(|| format!("failed to commit note file {}", target.display()))?;
        Ok(())
    }

    async fn mutate_note<F>(&self, note_id: &str, f: F) -> Result<Note>
    where
        F: FnOnce(&mut Note) -> Result<()>,
    {
        let _guard = self.locks.acquire(note_id).await;
        let mut note = self.read_note_sync(note_id)?;
        f(&mut note)?;
        if note.kind == NoteKind::Checklist {
            assign_deterministic_item_ids(&mut note.items);
        }
        note.updated_at = Utc::now();
        self.write_note_atomic(&note)?;
        Ok(note)
    }
}

#[async_trait]
impl NoteBackend for MarkdownBackend {
    async fn list(&self) -> Result<Vec<Note>> {
        if !self.notes_dir.exists() {
            return Ok(Vec::new());
        }
        let mut notes = Vec::new();
        for entry in fs::read_dir(&self.notes_dir)
            .with_context(|| format!("failed to read notes dir {}", self.notes_dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.starts_with('.') || !file_name.ends_with(".md") {
                continue;
            }
            let fallback_id = file_name.trim_end_matches(".md");
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("failed to read note file {}", path.display()))?;
            let note = parse_note_markdown(&raw, fallback_id)
                .with_context(|| format!("failed to parse note file {}", path.display()))?;
            notes.push(note);
        }
        Ok(notes)
    }

    async fn get(&self, note_id: &str) -> Result<Note> {
        let _guard = self.locks.acquire(note_id).await;
        self.read_note_sync(note_id)
    }

    async fn search(&self, query: &str) -> Result<Vec<Note>> {
        let notes = self.list().await?;
        Ok(notes
            .into_iter()
            .filter(|note| note.matches_query(query))
            .collect())
    }

    async fn create(&self, req: CreateNoteRequest) -> Result<Note> {
        let now = Utc::now();
        let id = generate_note_id(now);
        let _guard = self.locks.acquire(&id).await;

        let mut items: Vec<ChecklistItem> = if req.kind == NoteKind::Checklist {
            req.items
                .into_iter()
                .map(|(text, checked)| ChecklistItem {
                    id: String::new(),
                    text,
                    checked,
                })
                .collect()
        } else {
            Vec::new()
        };
        assign_deterministic_item_ids(&mut items);

        let body = if req.kind == NoteKind::Checklist {
            String::new()
        } else {
            req.body
        };

        let note = Note {
            id,
            title: req.title,
            kind: req.kind,
            body,
            items,
            pinned: req.pinned,
            archived: false,
            trashed: false,
            color: req.color,
            labels: req.labels,
            created_at: now,
            updated_at: now,
        };
        self.write_note_atomic(&note)?;
        Ok(note)
    }

    async fn update(&self, note_id: &str, req: UpdateNoteRequest) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            if let Some(title) = req.title {
                note.title = title;
            }
            if let Some(body) = req.body {
                if note.kind == NoteKind::Note {
                    note.body = body;
                }
            }
            if let Some(labels) = req.labels {
                note.labels = labels;
            }
            Ok(())
        })
        .await
    }

    async fn add_item(
        &self,
        note_id: &str,
        text: &str,
        checked: bool,
        index: Option<usize>,
    ) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            if note.kind != NoteKind::Checklist {
                bail!("note {note_id} is not a checklist");
            }
            let item = ChecklistItem {
                id: String::new(),
                text: text.to_string(),
                checked,
            };
            let pos = index.map_or(note.items.len(), |i| i.min(note.items.len()));
            note.items.insert(pos, item);
            Ok(())
        })
        .await
    }

    async fn update_item(&self, note_id: &str, item_id: &str, text: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            let item = note
                .items
                .iter_mut()
                .find(|it| it.id == item_id)
                .ok_or_else(|| anyhow!("checklist item {item_id} not found in note {note_id}"))?;
            item.text = text.to_string();
            Ok(())
        })
        .await
    }

    async fn remove_item(&self, note_id: &str, item_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            let before = note.items.len();
            note.items.retain(|it| it.id != item_id);
            if note.items.len() == before {
                bail!("checklist item {item_id} not found in note {note_id}");
            }
            Ok(())
        })
        .await
    }

    async fn set_items_checked(&self, note_id: &str, updates: &[(String, bool)]) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            let map: HashMap<&str, bool> = updates
                .iter()
                .map(|(id, checked)| (id.as_str(), *checked))
                .collect();
            for item in &mut note.items {
                if let Some(&checked) = map.get(item.id.as_str()) {
                    item.checked = checked;
                }
            }
            Ok(())
        })
        .await
    }

    async fn reorder_items(&self, note_id: &str, item_ids: &[String]) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            reorder_items_in_place(&mut note.items, item_ids);
            Ok(())
        })
        .await
    }

    async fn pin(&self, note_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.pinned = true;
            Ok(())
        })
        .await
    }

    async fn unpin(&self, note_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.pinned = false;
            Ok(())
        })
        .await
    }

    async fn set_color(&self, note_id: &str, color: NoteColor) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.color = color;
            Ok(())
        })
        .await
    }

    async fn archive(&self, note_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.archived = true;
            Ok(())
        })
        .await
    }

    async fn unarchive(&self, note_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.archived = false;
            Ok(())
        })
        .await
    }

    async fn trash(&self, note_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.trashed = true;
            Ok(())
        })
        .await
    }

    async fn untrash(&self, note_id: &str) -> Result<Note> {
        self.mutate_note(note_id, |note| {
            note.trashed = false;
            Ok(())
        })
        .await
    }

    async fn delete(&self, note_id: &str) -> Result<()> {
        let _guard = self.locks.acquire(note_id).await;
        let path = self.note_path(note_id)?;
        if path.exists() {
            fs::remove_file(&path)
                .with_context(|| format!("failed to delete note file {}", path.display()))?;
        }
        Ok(())
    }

    async fn apply_checklist_steps(
        &self,
        note_id: &str,
        steps: &[ChecklistSyncStep],
    ) -> Result<Note> {
        if steps.is_empty() {
            return self.get(note_id).await;
        }
        self.mutate_note(note_id, |note| {
            if note.kind != NoteKind::Checklist {
                bail!("note {note_id} is not a checklist");
            }
            for step in steps {
                match step {
                    ChecklistSyncStep::UpdateTitle(title) => {
                        note.title = title.clone();
                    }
                    ChecklistSyncStep::RemoveItems(ids) => {
                        let remove_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
                        note.items.retain(|it| !remove_set.contains(it.id.as_str()));
                    }
                    ChecklistSyncStep::UpdateItem { item_id, text } => {
                        if let Some(item) = note.items.iter_mut().find(|it| it.id == *item_id) {
                            item.text = text.clone();
                        }
                    }
                    ChecklistSyncStep::SetItemsChecked(updates) => {
                        let map: HashMap<&str, bool> = updates
                            .iter()
                            .map(|(id, checked)| (id.as_str(), *checked))
                            .collect();
                        for item in &mut note.items {
                            if let Some(&checked) = map.get(item.id.as_str()) {
                                item.checked = checked;
                            }
                        }
                    }
                    ChecklistSyncStep::ReorderItems(order) => {
                        reorder_items_in_place(&mut note.items, order);
                    }
                    ChecklistSyncStep::AddItem {
                        text,
                        checked,
                        index,
                    } => {
                        let pos = index.map_or(note.items.len(), |i| i.min(note.items.len()));
                        note.items.insert(
                            pos,
                            ChecklistItem {
                                id: String::new(),
                                text: text.clone(),
                                checked: *checked,
                            },
                        );
                    }
                }
            }
            Ok(())
        })
        .await
    }
}

fn reorder_items_in_place(items: &mut Vec<ChecklistItem>, item_ids: &[String]) {
    let mut by_id: HashMap<String, ChecklistItem> =
        items.drain(..).map(|it| (it.id.clone(), it)).collect();
    let mut reordered = Vec::with_capacity(by_id.len());
    for id in item_ids {
        if let Some(item) = by_id.remove(id) {
            reordered.push(item);
        }
    }
    // Keep any items omitted from `item_ids` in deterministic ID order so nothing is silently lost.
    if !by_id.is_empty() {
        let mut remaining: Vec<ChecklistItem> = by_id.into_values().collect();
        remaining.sort_by(|a, b| a.id.cmp(&b.id));
        reordered.extend(remaining);
    }
    *items = reordered;
}

fn validate_note_id(note_id: &str) -> Result<()> {
    if note_id.is_empty()
        || note_id.starts_with('.')
        || note_id.contains('/')
        || note_id.contains('\\')
        || note_id.contains("..")
    {
        bail!("invalid note id: {note_id:?}");
    }
    Ok(())
}

fn generate_note_id(now: DateTime<Utc>) -> String {
    let suffix: u32 = rand::thread_rng().gen();
    format!("{}-{suffix:08x}", now.format("%Y%m%d-%H%M%S"))
}

/// Assign deterministic item IDs derived cleanly from `(item.text, occurrence_index)`
/// so Markdown files remain 100% pure human-readable text without hidden ID comments.
pub fn assign_deterministic_item_ids(items: &mut [ChecklistItem]) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for item in items.iter_mut() {
        let occ = {
            let entry = seen.entry(item.text.clone()).or_insert(0);
            let current = *entry;
            *entry += 1;
            current
        };
        item.id = deterministic_item_id(&item.text, occ);
    }
}

/// Compute a deterministic, platform-independent item ID from item text and occurrence index.
pub fn deterministic_item_id(text: &str, occurrence: usize) -> String {
    // FNV-1a 64-bit hash over text + NUL + occurrence
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(0x100000001b3);
    for byte in (occurrence as u64).to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("item-{hash:016x}")
}

/// Serialize a [`Note`] into pure human-readable Markdown with YAML frontmatter.
pub fn serialize_note_markdown(note: &Note) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", format_yaml_scalar(&note.id)));
    out.push_str(&format!("title: {}\n", format_yaml_scalar(&note.title)));
    out.push_str(&format!("kind: {}\n", note.kind.as_str()));
    out.push_str(&format!("pinned: {}\n", note.pinned));
    out.push_str(&format!("archived: {}\n", note.archived));
    out.push_str(&format!("trashed: {}\n", note.trashed));
    out.push_str(&format!("color: {}\n", note.color.as_str()));
    if note.labels.is_empty() {
        out.push_str("labels: []\n");
    } else {
        out.push_str("labels:\n");
        for label in &note.labels {
            out.push_str(&format!("  - {}\n", format_yaml_scalar(label)));
        }
    }
    out.push_str(&format!("created_at: {}\n", note.created_at.to_rfc3339()));
    out.push_str(&format!("updated_at: {}\n", note.updated_at.to_rfc3339()));
    out.push_str("---\n");

    match note.kind {
        NoteKind::Checklist => {
            if !note.items.is_empty() {
                out.push('\n');
                for item in &note.items {
                    let mark = if item.checked { 'x' } else { ' ' };
                    out.push_str(&format!("- [{mark}] {}\n", item.text));
                }
            }
        }
        NoteKind::Note => {
            if !note.body.is_empty() {
                out.push('\n');
                out.push_str(&note.body);
                if !note.body.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }

    out
}

/// Parse a pure human-readable Markdown note file (with optional YAML frontmatter) into a [`Note`].
pub fn parse_note_markdown(raw: &str, fallback_id: &str) -> Result<Note> {
    let normalized = raw.replace("\r\n", "\n");
    let (frontmatter, body_raw) = split_frontmatter(&normalized);

    let now = Utc::now();
    let mut id = fallback_id.to_string();
    let mut title = String::new();
    let mut kind = NoteKind::Note;
    let mut pinned = false;
    let mut archived = false;
    let mut trashed = false;
    let mut color = NoteColor::Default;
    let mut labels: Vec<String> = Vec::new();
    let mut created_at: Option<DateTime<Utc>> = None;
    let mut updated_at: Option<DateTime<Utc>> = None;

    if let Some(fm) = frontmatter {
        let mut in_labels_block = false;
        for line in fm.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if in_labels_block {
                if let Some(item_raw) = trimmed.strip_prefix("- ") {
                    labels.push(parse_yaml_scalar(item_raw)?);
                    continue;
                } else if trimmed == "-" {
                    labels.push(String::new());
                    continue;
                } else if !line.starts_with(' ') && !line.starts_with('\t') {
                    in_labels_block = false;
                }
            }

            let Some((key, val_raw)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let val = val_raw.trim();

            match key {
                "id" => {
                    let parsed = parse_yaml_scalar(val)?;
                    if !parsed.is_empty() {
                        id = parsed;
                    }
                }
                "title" => {
                    title = parse_yaml_scalar(val)?;
                }
                "kind" => {
                    let parsed = parse_yaml_scalar(val)?;
                    kind = parsed.parse().unwrap_or(NoteKind::Note);
                }
                "pinned" => {
                    pinned = parse_yaml_bool(val);
                }
                "archived" => {
                    archived = parse_yaml_bool(val);
                }
                "trashed" => {
                    trashed = parse_yaml_bool(val);
                }
                "color" => {
                    let parsed = parse_yaml_scalar(val)?;
                    color = NoteColor::from_str_lossy(&parsed);
                }
                "labels" => {
                    labels.clear();
                    if val.is_empty() {
                        in_labels_block = true;
                    } else if val == "[]" {
                        in_labels_block = false;
                    } else if val.starts_with('[') && val.ends_with(']') {
                        labels = parse_yaml_inline_list(&val[1..val.len() - 1])?;
                        in_labels_block = false;
                    } else {
                        labels.push(parse_yaml_scalar(val)?);
                        in_labels_block = false;
                    }
                }
                "created_at" => {
                    let parsed = parse_yaml_scalar(val)?;
                    if let Ok(dt) = DateTime::parse_from_rfc3339(&parsed) {
                        created_at = Some(dt.with_timezone(&Utc));
                    }
                }
                "updated_at" => {
                    let parsed = parse_yaml_scalar(val)?;
                    if let Ok(dt) = DateTime::parse_from_rfc3339(&parsed) {
                        updated_at = Some(dt.with_timezone(&Utc));
                    }
                }
                _ => {}
            }
        }
    }

    // Strip the single optional separator blank line after `---\n` and one trailing newline.
    let body_trimmed = body_raw
        .strip_prefix('\n')
        .unwrap_or(body_raw)
        .strip_suffix('\n')
        .unwrap_or_else(|| body_raw.strip_prefix('\n').unwrap_or(body_raw));

    let (body, items) = match kind {
        NoteKind::Checklist => {
            let mut parsed_items = parse_checklist_lines(body_trimmed);
            assign_deterministic_item_ids(&mut parsed_items);
            (String::new(), parsed_items)
        }
        NoteKind::Note => (body_trimmed.to_string(), Vec::new()),
    };

    let created = created_at.or(updated_at).unwrap_or(now);
    let updated = updated_at.unwrap_or(created);

    Ok(Note {
        id,
        title,
        kind,
        body,
        items,
        pinned,
        archived,
        trashed,
        color,
        labels,
        created_at: created,
        updated_at: updated,
    })
}

fn split_frontmatter(input: &str) -> (Option<&str>, &str) {
    let Some(rest) = input.strip_prefix("---\n") else {
        return (None, input);
    };
    if let Some(after_empty) = rest.strip_prefix("---\n") {
        return (Some(""), after_empty);
    }
    if rest == "---" {
        return (Some(""), "");
    }
    if let Some(idx) = rest.find("\n---\n") {
        let fm = &rest[..idx];
        let body = &rest[idx + 5..];
        return (Some(fm), body);
    }
    if let Some(fm) = rest.strip_suffix("\n---") {
        return (Some(fm), "");
    }
    (None, input)
}

fn parse_checklist_lines(body: &str) -> Vec<ChecklistItem> {
    let mut items = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((text, checked)) = parse_checklist_line(trimmed) {
            items.push(ChecklistItem {
                id: String::new(),
                text,
                checked,
            });
        }
    }
    items
}

pub(crate) fn parse_checklist_line(trimmed: &str) -> Option<(String, bool)> {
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

fn parse_yaml_bool(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "true" | "yes" | "1"
    )
}

fn needs_yaml_quoting(s: &str) -> bool {
    if s.is_empty() || s.starts_with(' ') || s.ends_with(' ') || s.starts_with('\t') {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
    ) {
        return true;
    }
    if s.starts_with('-')
        || s.starts_with('?')
        || s.starts_with(':')
        || s.starts_with('#')
        || s.starts_with('&')
        || s.starts_with('*')
        || s.starts_with('!')
        || s.starts_with('|')
        || s.starts_with('>')
        || s.starts_with('%')
        || s.starts_with('@')
        || s.starts_with('`')
    {
        return true;
    }
    s.chars().any(|c| {
        matches!(
            c,
            ':' | '#' | '"' | '\'' | '\\' | '\n' | '\r' | '\t' | '[' | ']' | '{' | '}' | ','
        )
    })
}

fn format_yaml_scalar(s: &str) -> String {
    if !needs_yaml_quoting(s) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn parse_yaml_scalar(raw: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty() || s == "null" || s == "~" {
        return Ok(String::new());
    }
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        let inner = &s[1..s.len() - 1];
        return Ok(inner.replace("''", "'"));
    }
    Ok(s.to_string())
}

fn parse_yaml_inline_list(inner: &str) -> Result<Vec<String>> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escape = false;

    for ch in inner.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                current.push(ch);
                escape = true;
            } else if ch == '"' {
                current.push(ch);
                in_double = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_single {
            current.push(ch);
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_double = true;
                current.push(ch);
            }
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            ',' => {
                let piece = current.trim();
                if !piece.is_empty() {
                    items.push(parse_yaml_scalar(piece)?);
                }
                current.clear();
            }
            other => current.push(other),
        }
    }
    let piece = current.trim();
    if !piece.is_empty() {
        items.push(parse_yaml_scalar(piece)?);
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_notes_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "keep_dash_md_{tag}_{}_{}",
            std::process::id(),
            rand::thread_rng().gen::<u32>()
        ))
    }

    #[test]
    fn yaml_frontmatter_and_text_note_round_trip() {
        let ts = DateTime::from_timestamp(1_735_000_000, 123_000_000).unwrap();
        let note = Note {
            id: "note-quoted-1".to_string(),
            title: "Q4 Plan: \"Launch\" #1 & Review".to_string(),
            kind: NoteKind::Note,
            body: "First paragraph.\n\n- Bullet one\n- Bullet two".to_string(),
            items: Vec::new(),
            pinned: true,
            archived: false,
            trashed: false,
            color: NoteColor::Coral,
            labels: vec!["work".to_string(), "priority: high".to_string()],
            created_at: ts,
            updated_at: ts,
        };

        let serialized = serialize_note_markdown(&note);
        assert!(!serialized.contains("<!--"));
        let parsed = parse_note_markdown(&serialized, "fallback").unwrap();
        assert_eq!(parsed, note);
    }

    #[test]
    fn yaml_frontmatter_and_checklist_round_trip_without_hidden_ids() {
        let ts = DateTime::from_timestamp(1_735_000_100, 0).unwrap();
        let mut items = vec![
            ChecklistItem {
                id: String::new(),
                text: "Buy milk".to_string(),
                checked: false,
            },
            ChecklistItem {
                id: String::new(),
                text: "Send status update".to_string(),
                checked: true,
            },
            ChecklistItem {
                id: String::new(),
                text: "Buy milk".to_string(),
                checked: true,
            },
        ];
        assign_deterministic_item_ids(&mut items);
        // Duplicate text items get distinct deterministic IDs via occurrence index
        assert_ne!(items[0].id, items[2].id);

        let note = Note {
            id: "list-1".to_string(),
            title: "Errands".to_string(),
            kind: NoteKind::Checklist,
            body: String::new(),
            items,
            pinned: false,
            archived: true,
            trashed: false,
            color: NoteColor::Yellow,
            labels: vec!["home".to_string()],
            created_at: ts,
            updated_at: ts,
        };

        let serialized = serialize_note_markdown(&note);
        assert!(!serialized.contains("<!--"));
        assert!(serialized.contains("- [ ] Buy milk\n"));
        assert!(serialized.contains("- [x] Send status update\n"));

        let parsed = parse_note_markdown(&serialized, "fallback").unwrap();
        assert_eq!(parsed, note);
    }

    #[test]
    fn parses_inline_yaml_labels_and_red_color_alias() {
        let raw = r#"---
id: custom-1
title: 'It''s a note'
kind: note
color: red
labels: [alpha, "beta: 2", 'gamma']
created_at: 2026-01-01T00:00:00Z
updated_at: 2026-01-01T00:00:00Z
---

Hello world
"#;
        let parsed = parse_note_markdown(raw, "fallback").unwrap();
        assert_eq!(parsed.id, "custom-1");
        assert_eq!(parsed.title, "It's a note");
        assert_eq!(parsed.color, NoteColor::Coral);
        assert_eq!(parsed.labels, vec!["alpha", "beta: 2", "gamma"]);
        assert_eq!(parsed.body, "Hello world");
    }

    #[tokio::test]
    async fn markdown_backend_crud_atomic_write_and_checklist_steps() {
        let dir = temp_notes_dir("crud");
        let backend = MarkdownBackend::new(dir.clone());

        // Create a checklist
        let created = backend
            .create(CreateNoteRequest {
                title: "Groceries".to_string(),
                kind: NoteKind::Checklist,
                body: String::new(),
                items: vec![
                    ("Milk".to_string(), false),
                    ("Eggs".to_string(), false),
                    ("Bread".to_string(), true),
                ],
                pinned: true,
                color: NoteColor::Green,
                labels: vec!["errands".to_string()],
            })
            .await
            .unwrap();

        assert_eq!(created.items.len(), 3);
        let fetched = backend.get(&created.id).await.unwrap();
        assert_eq!(fetched, created);

        // Apply checklist steps in one atomic batch
        let milk_id = created.items[0].id.clone();
        let eggs_id = created.items[1].id.clone();
        let bread_id = created.items[2].id.clone();

        let updated = backend
            .apply_checklist_steps(
                &created.id,
                &[
                    ChecklistSyncStep::UpdateTitle("Weekend Groceries".to_string()),
                    ChecklistSyncStep::RemoveItems(vec![eggs_id]),
                    ChecklistSyncStep::UpdateItem {
                        item_id: milk_id.clone(),
                        text: "Oat Milk".to_string(),
                    },
                    ChecklistSyncStep::SetItemsChecked(vec![(milk_id.clone(), true)]),
                    ChecklistSyncStep::ReorderItems(vec![bread_id.clone(), milk_id.clone()]),
                    ChecklistSyncStep::AddItem {
                        text: "Coffee".to_string(),
                        checked: false,
                        index: Some(1),
                    },
                ],
            )
            .await
            .unwrap();

        assert_eq!(updated.title, "Weekend Groceries");
        let summary: Vec<(&str, bool)> = updated
            .items
            .iter()
            .map(|it| (it.text.as_str(), it.checked))
            .collect();
        assert_eq!(
            summary,
            vec![("Bread", true), ("Coffee", false), ("Oat Milk", true)]
        );

        // Re-read from disk to confirm atomic persistence & deterministic ID stability
        let reloaded = backend.get(&created.id).await.unwrap();
        assert_eq!(reloaded.items, updated.items);

        // Flags & delete
        let colored = backend
            .set_color(&created.id, NoteColor::Mauve)
            .await
            .unwrap();
        assert_eq!(colored.color, NoteColor::Mauve);
        let archived = backend.archive(&created.id).await.unwrap();
        assert!(archived.archived);
        let trashed = backend.trash(&created.id).await.unwrap();
        assert!(trashed.trashed);

        assert_eq!(backend.list().await.unwrap().len(), 1);
        backend.delete(&created.id).await.unwrap();
        assert!(backend.list().await.unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn markdown_backend_and_diff_checklist_end_to_end() {
        use crate::diff::{diff_checklist, export_note_to_markdown, parse_edited_markdown};

        let dir = temp_notes_dir("e2e_diff");
        let backend = MarkdownBackend::new(dir.clone());

        let orig = backend
            .create(CreateNoteRequest {
                title: "Release Checklist".to_string(),
                kind: NoteKind::Checklist,
                body: String::new(),
                items: vec![
                    ("Run fmt".to_string(), true),
                    ("Run clippy".to_string(), false),
                    ("Draft notes".to_string(), false),
                ],
                pinned: false,
                color: NoteColor::Blue,
                labels: vec!["release".to_string()],
            })
            .await
            .unwrap();

        let exported = export_note_to_markdown(&orig);
        assert!(exported.starts_with("# Release Checklist\n\n"));

        let user_edited_md = "\
# Release v0.1

- [x] Run clippy
- [x] Run fmt
- [ ] Publish crate
- [ ] Draft release notes
";
        let edited = parse_edited_markdown(user_edited_md, NoteKind::Checklist);
        let steps = diff_checklist(&orig, &edited);
        assert!(!steps.is_empty());

        let updated = backend
            .apply_checklist_steps(&orig.id, &steps)
            .await
            .unwrap();
        assert_eq!(updated.title, "Release v0.1");
        let got: Vec<(String, bool)> = updated
            .items
            .iter()
            .map(|it| (it.text.clone(), it.checked))
            .collect();
        assert_eq!(got, edited.items);

        // Reloading from disk matches identically
        let reloaded = backend.get(&orig.id).await.unwrap();
        assert_eq!(reloaded, updated);

        let _ = fs::remove_dir_all(&dir);
    }
}
