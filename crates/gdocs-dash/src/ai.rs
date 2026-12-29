//! `gdocs-dash` AI threads (`✦ AI` inline streaming Q&A on DocPage & SheetPage)
//! and Dashboard `AgyModal` context helpers backed by `dash_ui::ai`.

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::ai::{default_agy_models, AgyContextChip, AgyModalContext, AgyModelEntry};
use dash_ui::modals::centered_fixed_rect;
use dash_ui::terminal::is_submit_key;
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};
use serde::{Deserialize, Serialize};

use crate::docs::ast::ParsedDocument;
use crate::docs::markdown_sync::{export_tab_to_markdown, sanitize_tab_filename};
use crate::model::{DriveFile, FileKind};
use crate::sheets::a1::{encode_tsv_rfc4180, format_cell_a1};
use crate::sheets::grid::WorkbookState;

/// Maximum inline context characters embedded directly in an `agy -p` prompt before
/// writing a full read-only snapshot under `~/.local/share/gdocs-dash/ai_context/`.
pub const MAX_AI_CONTEXT_CHARS: usize = 20_000;

/// One completed question + answer turn inside a local `✦ AI` thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiTurn {
    pub question: String,
    pub answer: String,
    pub timestamp: DateTime<Utc>,
}

/// Persistent local `✦ AI` conversation thread attached to a Google Doc or Sheet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiThread {
    pub id: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    pub doc_id: String,
    #[serde(default)]
    pub anchor_quote: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub turns: Vec<AiTurn>,
    #[serde(skip)]
    pub pending_question: Option<String>,
    #[serde(skip)]
    pub streaming_buffer: String,
    #[serde(skip)]
    pub running: bool,
    #[serde(skip)]
    pub error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Mode of the inline/modal `✦ Ask AI` / `✦ Follow up` composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiComposerKind {
    NewQuestion {
        anchor_quote: Option<String>,
    },
    FollowUp {
        thread_id: String,
        conversation_id: Option<String>,
    },
}

/// Outcome of handling a key in [`AiComposerModal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiComposerAction {
    None,
    Cancel,
    RequestDiscard,
    Submit {
        kind: AiComposerKind,
        question: String,
        model: Option<String>,
    },
}

/// Inline (wide terminals) / centered-modal (narrow terminals) composer for `✦ Ask AI` & `✦ Follow up`.
#[derive(Debug, Clone)]
pub struct AiComposerModal {
    pub open: bool,
    pub kind: AiComposerKind,
    pub input: ViInput,
    pub models: Vec<AgyModelEntry>,
    pub selected_model: Option<String>,
    pub model_picker_open: bool,
    pub model_picker_cursor: usize,
}

impl Default for AiComposerModal {
    fn default() -> Self {
        Self {
            open: false,
            kind: AiComposerKind::NewQuestion { anchor_quote: None },
            input: ViInput::new(true, ViMode::Insert).with_placeholder("Ask AI about this doc..."),
            models: default_agy_models(),
            selected_model: None,
            model_picker_open: false,
            model_picker_cursor: 0,
        }
    }
}

impl AiComposerModal {
    pub fn open_new(&mut self, anchor_quote: Option<String>) {
        self.open = true;
        self.kind = AiComposerKind::NewQuestion { anchor_quote };
        self.input =
            ViInput::new(true, ViMode::Insert).with_placeholder("Ask AI... (C-↵ Ask, C-o Model)");
        self.model_picker_open = false;
        self.model_picker_cursor = 0;
    }

    pub fn open_follow_up(&mut self, thread_id: String, conversation_id: Option<String>) {
        self.open = true;
        self.kind = AiComposerKind::FollowUp {
            thread_id,
            conversation_id,
        };
        self.input = ViInput::new(true, ViMode::Insert)
            .with_placeholder("Follow up... (C-↵ Ask, C-o Model)");
        self.model_picker_open = false;
        self.model_picker_cursor = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.model_picker_open = false;
        self.input.clear();
    }

    pub fn set_models(&mut self, models: Vec<AgyModelEntry>) {
        if !models.is_empty() {
            self.models = models;
        }
    }

    pub fn has_draft(&self) -> bool {
        !self.input.text().trim().is_empty()
    }

    pub fn active_model_label(&self) -> &str {
        self.selected_model
            .as_deref()
            .and_then(|id| self.models.iter().find(|m| m.id == id))
            .map(|m| m.label.as_str())
            .or(self.selected_model.as_deref())
            .unwrap_or("default")
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AiComposerAction {
        if !self.open {
            return AiComposerAction::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if self.model_picker_open {
            let total = self.models.len() + 1;
            match key.code {
                KeyCode::Esc => self.model_picker_open = false,
                KeyCode::Char('o') if ctrl => self.model_picker_open = false,
                KeyCode::Char('j') | KeyCode::Down => {
                    self.model_picker_cursor = (self.model_picker_cursor + 1) % total;
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.model_picker_cursor = (self.model_picker_cursor + total - 1) % total;
                }
                KeyCode::Enter => {
                    if self.model_picker_cursor == 0 {
                        self.selected_model = None;
                    } else if let Some(m) = self.models.get(self.model_picker_cursor - 1) {
                        self.selected_model = Some(m.id.clone());
                    }
                    self.model_picker_open = false;
                }
                _ => {}
            }
            return AiComposerAction::None;
        }

        if ctrl && key.code == KeyCode::Char('o') {
            self.model_picker_open = true;
            self.model_picker_cursor = self
                .selected_model
                .as_deref()
                .and_then(|id| self.models.iter().position(|m| m.id == id))
                .map(|i| i + 1)
                .unwrap_or(0);
            return AiComposerAction::None;
        }

        if ctrl && key.code == KeyCode::Char('c') {
            if self.has_draft() {
                return AiComposerAction::RequestDiscard;
            }
            self.close();
            return AiComposerAction::Cancel;
        }

        if is_submit_key(key) || (key.code == KeyCode::Enter && self.input.mode() == ViMode::Normal)
        {
            let question = self.input.text().trim().to_string();
            if !question.is_empty() {
                let kind = self.kind.clone();
                let model = self.selected_model.clone();
                self.close();
                return AiComposerAction::Submit {
                    kind,
                    question,
                    model,
                };
            }
            return AiComposerAction::None;
        }

        if key.code == KeyCode::Esc && self.input.mode() == ViMode::Normal {
            if self.has_draft() {
                return AiComposerAction::RequestDiscard;
            }
            self.close();
            return AiComposerAction::Cancel;
        }

        match self.input.handle_key(key) {
            ViAction::Escape => {
                if self.has_draft() {
                    AiComposerAction::RequestDiscard
                } else {
                    self.close();
                    AiComposerAction::Cancel
                }
            }
            _ => AiComposerAction::None,
        }
    }

    /// Render centered modal fallback on narrow terminals (`< 60` Docs / `< 76` Sheets).
    pub fn render_centered(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if !self.open || area.width < 28 || area.height < 9 {
            return None;
        }
        let rect = centered_fixed_rect(68.min(area.width.saturating_sub(2)), 13, area);
        Clear.render(rect, buf);
        let title = match &self.kind {
            AiComposerKind::NewQuestion { .. } => {
                format!(" ✦ Ask AI [{}] ", self.active_model_label())
            }
            AiComposerKind::FollowUp { .. } => {
                format!(" ✦ Follow up [{}] ", self.active_model_label())
            }
        };
        let block = Block::default()
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_MAUVE))
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 5 || inner.width < 16 {
            return None;
        }

        let mut y = inner.y;
        if let AiComposerKind::NewQuestion {
            anchor_quote: Some(q),
        } = &self.kind
        {
            let clipped: String = q.replace('\n', " ").chars().take(60).collect();
            buf.set_line(
                inner.x + 1,
                y,
                &Line::from(Span::styled(
                    format!("Anchor: “{clipped}”"),
                    Style::default()
                        .fg(theme::MOCHA_SUBTEXT0)
                        .add_modifier(Modifier::ITALIC),
                )),
                inner.width.saturating_sub(2),
            );
            y += 2;
        }

        let input_h = (inner.y + inner.height.saturating_sub(2)).saturating_sub(y);
        let input_rect = Rect::new(
            inner.x + 1,
            y,
            inner.width.saturating_sub(2),
            input_h.max(1),
        );
        let cursor = self.input.render(input_rect, buf, !self.model_picker_open);

        buf.set_line(
            inner.x + 1,
            inner.y + inner.height.saturating_sub(1),
            &Line::from(Span::styled(
                "C-↵ Ask · C-o Model · ↵ Newline · Esc×2 Cancel",
                theme::dim_style(),
            )),
            inner.width.saturating_sub(2),
        );
        cursor
    }

    /// Render the floating model picker overlay when `C-o` is open (works for both inline & modal).
    pub fn render_model_picker_overlay(&self, area: Rect, buf: &mut Buffer) {
        if !self.open || !self.model_picker_open || area.width < 30 || area.height < 8 {
            return;
        }
        let h = ((self.models.len() + 4) as u16).clamp(7, area.height.saturating_sub(4));
        let w = 54u16.min(area.width.saturating_sub(4));
        let rect = centered_fixed_rect(w, h, area);
        Clear.render(rect, buf);
        let block = Block::default()
            .title(Span::styled(
                " ✦ Select AI Model ",
                Style::default()
                    .fg(theme::MOCHA_MAUVE)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme::MOCHA_MAUVE))
            .style(theme::modal_bg_style());
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 2 || inner.width < 10 {
            return;
        }

        let list_h = usize::from(inner.height.saturating_sub(1));
        let scroll = self
            .model_picker_cursor
            .saturating_sub(list_h.saturating_sub(1));
        let mut rows: Vec<(String, String, bool)> = vec![(
            "Default model".to_string(),
            "(agy default)".to_string(),
            self.selected_model.is_none(),
        )];
        for m in &self.models {
            let active = self.selected_model.as_deref() == Some(m.id.as_str());
            rows.push((m.label.clone(), m.id.clone(), active));
        }

        for (i, (label, id, active)) in rows.iter().enumerate().skip(scroll).take(list_h) {
            let ry = inner.y + (i - scroll) as u16;
            let sel = i == self.model_picker_cursor;
            let bg = if sel {
                theme::MOCHA_SURFACE0
            } else {
                Color::Reset
            };
            for x in inner.x..inner.x + inner.width {
                buf[(x, ry)].set_symbol(" ").set_bg(bg);
            }
            let line = Line::from(vec![
                Span::styled(
                    if *active { "● " } else { "  " },
                    Style::default().fg(theme::MOCHA_GREEN).bg(bg),
                ),
                Span::styled(
                    label.clone(),
                    Style::default()
                        .fg(theme::MOCHA_TEXT)
                        .bg(bg)
                        .add_modifier(if sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(format!("  {id}"), theme::dim_style().bg(bg)),
            ]);
            buf.set_line(inner.x + 1, ry, &line, inner.width.saturating_sub(2));
        }

        let fy = inner.y + inner.height.saturating_sub(1);
        buf.set_line(
            inner.x + 1,
            fy,
            &Line::from(vec![
                Span::styled("j/k", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Move  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("↵", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Select  ", theme::key_label_style().bg(Color::Reset)),
                Span::styled("Esc", theme::key_hint_style().bg(Color::Reset)),
                Span::styled(" Back", theme::key_label_style().bg(Color::Reset)),
            ]),
            inner.width.saturating_sub(2),
        );
    }
}

/// Build `<GDOC_CONTEXT>` prompt for a Google Doc question, writing a full read-only snapshot
/// to `ai_context_dir/<doc_id>.md` whenever the full Markdown exceeds [`MAX_AI_CONTEXT_CHARS`].
pub fn build_doc_ai_prompt(
    file: &DriveFile,
    doc: &ParsedDocument,
    active_tab: usize,
    anchor_quote: Option<&str>,
    question: &str,
    ai_context_dir: &Path,
) -> String {
    let mut used = HashSet::new();
    let mut full_md = String::new();
    for (ti, tab) in doc.tabs.iter().enumerate() {
        let fname = sanitize_tab_filename(&tab.title, ti, &mut used);
        let exp = export_tab_to_markdown(ti, tab, fname);
        if doc.tabs.len() > 1 {
            let active_mark = if ti == active_tab { " (active)" } else { "" };
            full_md.push_str(&format!("\n## Tab: {}{}\n\n", tab.title, active_mark));
        }
        full_md.push_str(&exp.markdown);
        full_md.push('\n');
    }

    let (embedded, snapshot_note) = if full_md.chars().count() > MAX_AI_CONTEXT_CHARS {
        let snap_path = ai_context_dir.join(format!("{}.md", file.id));
        let note = if std::fs::create_dir_all(ai_context_dir).is_ok()
            && std::fs::write(&snap_path, &full_md).is_ok()
        {
            format!(
                "\n[Truncated at {MAX_AI_CONTEXT_CHARS} chars; full read-only snapshot saved at {}]",
                snap_path.display()
            )
        } else {
            format!("\n[Truncated at {MAX_AI_CONTEXT_CHARS} chars]")
        };
        let clipped: String = full_md.chars().take(MAX_AI_CONTEXT_CHARS).collect();
        (clipped, note)
    } else {
        (full_md, String::new())
    };

    let anchor_line = anchor_quote
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|q| format!("Anchored selection/paragraph: \"{q}\"\n"))
        .unwrap_or_default();

    format!(
        "You are answering a concise question inside a terminal Google Docs reader sidebar.\n\
         Respond clearly in plain text (avoid wide tables).\n\n\
         <GDOC_CONTEXT>\n\
         Title: {}\n\
         URL: {}\n\
         {anchor_line}\n\
         {embedded}{snapshot_note}\n\
         </GDOC_CONTEXT>\n\n\
         Question: {}",
        file.name,
        file.web_url(),
        question.trim()
    )
}

/// Build `<GSHEET_CONTEXT>` prompt for a Google Sheet question, writing a full read-only snapshot
/// to `ai_context_dir/<doc_id>.md` whenever the exported TSV exceeds [`MAX_AI_CONTEXT_CHARS`].
pub fn build_sheet_ai_prompt(
    file: &DriveFile,
    workbook: &WorkbookState,
    anchor_quote: Option<&str>,
    cursor_row: usize,
    cursor_col: usize,
    question: &str,
    ai_context_dir: &Path,
) -> String {
    let mut full_text = String::new();
    if let Some(grid) = workbook.active() {
        let max_r = grid.last_populated_row().min(200);
        let max_c = grid.last_populated_col().min(40);
        let mut matrix = Vec::with_capacity(max_r + 1);
        for r in 0..=max_r {
            let mut row = Vec::with_capacity(max_c + 1);
            for c in 0..=max_c {
                row.push(grid.display_value(r, c));
            }
            matrix.push(row);
        }
        full_text.push_str(&format!(
            "Active worksheet: {} (active cell: {})\n\n",
            grid.title,
            format_cell_a1(cursor_row, cursor_col)
        ));
        full_text.push_str(&encode_tsv_rfc4180(&matrix));
    }

    let (embedded, snapshot_note) = if full_text.chars().count() > MAX_AI_CONTEXT_CHARS {
        let snap_path = ai_context_dir.join(format!("{}.md", file.id));
        let note = if std::fs::create_dir_all(ai_context_dir).is_ok()
            && std::fs::write(&snap_path, &full_text).is_ok()
        {
            format!(
                "\n[Truncated at {MAX_AI_CONTEXT_CHARS} chars; full read-only snapshot saved at {}]",
                snap_path.display()
            )
        } else {
            format!("\n[Truncated at {MAX_AI_CONTEXT_CHARS} chars]")
        };
        let clipped: String = full_text.chars().take(MAX_AI_CONTEXT_CHARS).collect();
        (clipped, note)
    } else {
        (full_text, String::new())
    };

    let anchor_line = anchor_quote
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|q| format!("Anchored cell/range: {q}\n"))
        .unwrap_or_default();

    format!(
        "You are answering a concise question inside a terminal Google Sheets viewer sidebar.\n\
         Respond clearly in plain text.\n\n\
         <GSHEET_CONTEXT>\n\
         Title: {}\n\
         URL: {}\n\
         {anchor_line}\n\
         {embedded}{snapshot_note}\n\
         </GSHEET_CONTEXT>\n\n\
         Question: {}",
        file.name,
        file.web_url(),
        question.trim()
    )
}

/// Build [`AgyModalContext`] for a Google Doc or Sheet selected on the `gdocs-dash` Dashboard.
pub fn build_dashboard_agy_context(file: &DriveFile, snippet: Option<&str>) -> AgyModalContext {
    let (kind_lbl, kind_color) = match file.kind {
        FileKind::Doc => ("Doc", theme::MOCHA_BLUE),
        FileKind::Sheet => ("Sheet", theme::MOCHA_GREEN),
    };
    let owner = file
        .owners
        .first()
        .map(|o| o.display().to_string())
        .unwrap_or_else(|| "Unknown".to_string());
    let snip = snippet.unwrap_or("").trim();
    let snippet_block = if snip.is_empty() {
        String::new()
    } else {
        format!("\nSnippet:\n{snip}\n")
    };
    let base_prompt = format!(
        "Context: Google {kind_lbl} \"{}\"\nID: {}\nURL: {}\nOwner: {owner}{snippet_block}",
        file.name,
        file.id,
        file.web_url()
    );
    let short_title: String = file.name.chars().take(24).collect();
    AgyModalContext {
        chips: vec![
            AgyContextChip::new(kind_lbl, file.name.clone(), kind_color),
            AgyContextChip::new("Owner", owner.clone(), theme::MOCHA_MAUVE),
        ],
        preview_sender: Some(owner),
        preview_text: if snip.is_empty() {
            file.web_url()
        } else {
            snip.to_string()
        },
        base_prompt,
        tab_title: format!("agy: {short_title}"),
        cwd: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_composer_submits_on_ctrl_enter_and_toggles_model_picker() {
        let mut comp = AiComposerModal::default();
        comp.open_new(Some("Key milestone".to_string()));
        comp.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(comp.model_picker_open);
        comp.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        comp.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!comp.model_picker_open);
        assert!(comp.selected_model.is_some());

        comp.input.insert_str("What are the risks?");
        match comp.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)) {
            AiComposerAction::Submit {
                kind,
                question,
                model,
            } => {
                assert_eq!(
                    kind,
                    AiComposerKind::NewQuestion {
                        anchor_quote: Some("Key milestone".to_string())
                    }
                );
                assert_eq!(question, "What are the risks?");
                assert!(model.is_some());
            }
            other => panic!("expected Submit, got {other:?}"),
        }
    }
}
