//! `gmail-dash` AI helpers backed by `dash_ui::ai` (`agy -p`):
//! - Thread `✦ AI Summary` structured JSON card
//! - `✦ Draft Reply` / `✦ Draft Reply All` & `✦ AI Revise` plain-English email drafting
//! - Natural-language Gmail search translation (`/` -> `Tab` `✦ NL Mode`)
//! - Interactive `AgyModal` context builder for threads

use std::collections::HashMap;

use anyhow::Result;
use dash_ui::ai::{
    invoke_agy_structured, invoke_agy_text, strip_code_fences, AgyContextChip, AgyModalContext,
    AgyRunConfig,
};
use dash_ui::theme;
use serde::{Deserialize, Serialize};

use crate::gmail::{Message, Thread};
use crate::ui::thread::ParsedMsgCache;

/// Structured JSON output for the inline `✦ AI Summary` card on `ThreadPage`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThreadAiSummary {
    #[serde(default)]
    pub tldr: Vec<String>,
    #[serde(default)]
    pub for_you: Vec<String>,
    #[serde(default)]
    pub next_steps: Vec<String>,
}

/// Runtime state of a cached per-thread `✦ AI Summary`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadAiSummaryState {
    Loading {
        latest_msg_id: String,
    },
    Ready {
        summary: ThreadAiSummary,
        latest_msg_id: String,
        collapsed: bool,
    },
    Error {
        message: String,
        latest_msg_id: String,
    },
}

impl ThreadAiSummaryState {
    pub fn latest_msg_id(&self) -> &str {
        match self {
            Self::Loading { latest_msg_id }
            | Self::Ready { latest_msg_id, .. }
            | Self::Error { latest_msg_id, .. } => latest_msg_id,
        }
    }

    pub fn is_stale(&self, current_latest_msg_id: &str) -> bool {
        !current_latest_msg_id.is_empty() && self.latest_msg_id() != current_latest_msg_id
    }
}

/// Structured JSON response for NL Gmail search translation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NlGmailSearchResponse {
    #[serde(default)]
    pub query: String,
}

const THREAD_SUMMARY_SCHEMA: &str = r#"{"type":"object","properties":{"tldr":{"type":"array","items":{"type":"string"},"description":"2-4 concise bullets summarizing the email thread"},"for_you":{"type":"array","items":{"type":"string"},"description":"Action items, mentions, or questions directed at the user (empty if none)"},"next_steps":{"type":"array","items":{"type":"string"},"description":"Concrete follow-ups or open decisions (empty if none)"}},"required":["tldr","for_you","next_steps"]}"#;

const NL_SEARCH_SCHEMA: &str = r#"{"type":"object","properties":{"query":{"type":"string","description":"Valid Gmail search query using Gmail operators (from:, to:, subject:, has:attachment, after:, before:, is:unread, label:, etc.)"}},"required":["query"]}"#;

/// Strip Markdown code fences and accidental `Subject:`/`To:`/`From:` headers from a drafted reply.
pub fn clean_draft_reply(raw: &str) -> String {
    let unfenced = strip_code_fences(raw).trim();
    let mut lines: Vec<&str> = unfenced.lines().collect();
    while let Some(first) = lines.first() {
        let lower = first.trim().to_ascii_lowercase();
        if lower.starts_with("subject:")
            || lower.starts_with("to:")
            || lower.starts_with("cc:")
            || lower.starts_with("from:")
            || lower.starts_with("re:")
        {
            lines.remove(0);
            while lines.first().is_some_and(|l| l.trim().is_empty()) {
                lines.remove(0);
            }
        } else {
            break;
        }
    }
    lines.join("\n").trim().to_string()
}

/// Build a bounded plain-text transcript of a Gmail thread for AI prompts.
pub fn format_thread_transcript(
    thread: &Thread,
    parsed_cache: &HashMap<String, ParsedMsgCache>,
    max_chars: usize,
) -> String {
    let mut out = format!(
        "Subject: {}\nThread ID: {}\n\n",
        thread.subject(),
        thread.id
    );
    for (idx, msg) in thread.messages.iter().enumerate() {
        let body = parsed_cache
            .get(&msg.id)
            .map(|p| p.plain_text.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(msg.snippet.as_str());
        let entry = format!(
            "--- Message {} ---\nFrom: {}\nTo: {}\nCc: {}\nDate: {}\n\n{}\n\n",
            idx + 1,
            msg.from(),
            msg.to(),
            msg.cc(),
            msg.date_header(),
            body.trim()
        );
        if out.len() + entry.len() > max_chars {
            let remaining = max_chars.saturating_sub(out.len());
            if remaining > 40 {
                let clipped: String = entry.chars().take(remaining).collect();
                out.push_str(&clipped);
                out.push_str("\n...[truncated]");
            }
            break;
        }
        out.push_str(&entry);
    }
    out
}

/// Build [`AgyModalContext`] for a Gmail thread (used by `qw` / `qW` on InboxList & ThreadPage).
pub fn build_thread_agy_context(
    thread: &Thread,
    parsed_cache: &HashMap<String, ParsedMsgCache>,
) -> AgyModalContext {
    let subj = thread.subject().to_string();
    let latest = thread.latest_message();
    let sender = latest.map(|m| m.from().to_string()).unwrap_or_default();
    let snippet = latest.map(|m| m.snippet.clone()).unwrap_or_default();
    let transcript = format_thread_transcript(thread, parsed_cache, 12_000);
    let base_prompt = format!(
        "Context: Gmail thread `{}` (subject: \"{}\").\n\n<EMAIL_THREAD>\n{}\n</EMAIL_THREAD>",
        thread.id, subj, transcript
    );
    let short_title: String = subj.chars().take(24).collect();
    AgyModalContext {
        chips: vec![
            AgyContextChip::new("Gmail", subj.clone(), theme::MOCHA_MAUVE),
            AgyContextChip::new("Msgs", thread.messages.len().to_string(), theme::MOCHA_BLUE),
        ],
        preview_sender: if sender.is_empty() {
            None
        } else {
            Some(sender)
        },
        preview_text: snippet,
        base_prompt,
        tab_title: format!("agy: {short_title}"),
        cwd: None,
    }
}

/// Return true if replying to `msg` involves multiple recipients (making Reply All distinct).
pub fn has_multiple_recipients(msg: &Message, user_email: Option<&str>) -> bool {
    let me = user_email.unwrap_or("").to_ascii_lowercase();
    let mut others = std::collections::HashSet::new();
    for raw in [msg.from(), msg.to(), msg.cc()] {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if !me.is_empty() && lower.contains(&me) {
                continue;
            }
            others.insert(lower);
        }
    }
    others.len() > 1
}

/// Summarize a Gmail thread into structured TL;DR / For You / Next Steps bullets.
pub async fn summarize_thread(
    cfg: &AgyRunConfig,
    thread: &Thread,
    parsed_cache: &HashMap<String, ParsedMsgCache>,
    user_email: Option<&str>,
) -> Result<ThreadAiSummary> {
    let transcript = format_thread_transcript(thread, parsed_cache, 14_000);
    let me_line = user_email
        .filter(|s| !s.trim().is_empty())
        .map(|e| format!("The signed-in user is: {e}\n"))
        .unwrap_or_default();
    let prompt = format!(
        "Summarize this email thread concisely for a busy terminal user.\n\
         {me_line}\
         Return ONLY valid JSON matching the schema with short, crisp plain-text bullets (no markdown headings).\n\n\
         <EMAIL_THREAD>\n{transcript}\n</EMAIL_THREAD>"
    );
    let (summary, _) =
        invoke_agy_structured::<ThreadAiSummary>(cfg, &prompt, THREAD_SUMMARY_SCHEMA).await?;
    Ok(summary)
}

/// Draft a plain-English email reply or reply-all using `agy -p`.
pub async fn draft_reply(
    cfg: &AgyRunConfig,
    thread: &Thread,
    target_msg: &Message,
    reply_all: bool,
    intent: &str,
    parsed_cache: &HashMap<String, ParsedMsgCache>,
    user_email: Option<&str>,
) -> Result<String> {
    let transcript = format_thread_transcript(thread, parsed_cache, 14_000);
    let mode = if reply_all { "Reply All" } else { "Reply" };
    let me_line = user_email
        .filter(|s| !s.trim().is_empty())
        .map(|e| format!("You are drafting on behalf of: {e}\n"))
        .unwrap_or_default();
    let intent_block = if intent.trim().is_empty() {
        "Write an appropriate, concise, natural reply addressing the latest message.".to_string()
    } else {
        format!("User intent: {}", intent.trim())
    };
    let prompt = format!(
        "Draft a {mode} email body to the message from `{}`.\n\
         {me_line}\
         {intent_block}\n\
         Rules:\n\
         - Return ONLY the email body text (no Subject/To headers, no markdown code fences, no commentary).\n\
         - Keep the tone concise, clear, and human.\n\n\
         <EMAIL_THREAD>\n{transcript}\n</EMAIL_THREAD>",
        target_msg.from()
    );
    let res = invoke_agy_text(cfg, &prompt).await?;
    Ok(clean_draft_reply(&res.response))
}

/// Revise an active composer draft using `agy -p` while preserving natural email formatting.
pub async fn revise_draft(
    cfg: &AgyRunConfig,
    current_draft: &str,
    subject: &str,
    to: &str,
    thread_excerpt: Option<&str>,
    intent: &str,
    user_email: Option<&str>,
) -> Result<String> {
    let me_line = user_email
        .filter(|s| !s.trim().is_empty())
        .map(|e| format!("Author email: {e}\n"))
        .unwrap_or_default();
    let intent_block = if intent.trim().is_empty() {
        "Polish for clarity, conciseness, and tone while preserving all meaning.".to_string()
    } else {
        format!("Revision instructions: {}", intent.trim())
    };
    let context_block = thread_excerpt
        .filter(|s| !s.trim().is_empty())
        .map(|t| format!("\n<THREAD_CONTEXT>\n{t}\n</THREAD_CONTEXT>\n"))
        .unwrap_or_default();
    let prompt = format!(
        "Revise the following email draft.\n\
         {me_line}\
         To: {to}\nSubject: {subject}\n\
         {intent_block}\n\
         Rules:\n\
         - Return ONLY the revised email body text (no Subject/To headers, no code fences, no preamble).\n\
         {context_block}\n\
         <CURRENT_DRAFT>\n{current_draft}\n</CURRENT_DRAFT>"
    );
    let res = invoke_agy_text(cfg, &prompt).await?;
    Ok(clean_draft_reply(&res.response))
}

/// Translate a natural-language request into a valid Gmail search query.
pub async fn translate_nl_search(
    cfg: &AgyRunConfig,
    nl_query: &str,
    today: &str,
    user_email: Option<&str>,
) -> Result<String> {
    let me_line = user_email
        .filter(|s| !s.trim().is_empty())
        .map(|e| format!("Signed-in user email: {e}\n"))
        .unwrap_or_default();
    let prompt = format!(
        "Convert this natural-language email search into a concise, accurate Gmail search query.\n\
         Today's date: {today}\n\
         {me_line}\
         Use standard Gmail operators (from:, to:, subject:, has:attachment, filename:, after:YYYY/MM/DD, before:YYYY/MM/DD, is:unread, is:starred, label:, etc.).\n\
         Return ONLY JSON matching the schema.\n\n\
         Request: {nl_query}"
    );
    let (parsed, _) =
        invoke_agy_structured::<NlGmailSearchResponse>(cfg, &prompt, NL_SEARCH_SCHEMA).await?;
    Ok(parsed.query.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_draft_reply_strips_fences_and_accidental_headers() {
        let raw = "```markdown\nSubject: Re: Launch\nTo: alice@example.com\n\nHi Alice,\n\nSounds great!\n```";
        assert_eq!(clean_draft_reply(raw), "Hi Alice,\n\nSounds great!");
    }

    #[test]
    fn thread_summary_state_tracks_staleness() {
        let st = ThreadAiSummaryState::Ready {
            summary: ThreadAiSummary {
                tldr: vec!["Launch approved".into()],
                for_you: vec!["Sign off by Friday".into()],
                next_steps: vec![],
            },
            latest_msg_id: "m1".to_string(),
            collapsed: false,
        };
        assert!(!st.is_stale("m1"));
        assert!(st.is_stale("m2"));
    }
}
