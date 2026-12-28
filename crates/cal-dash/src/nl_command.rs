//! Natural-language calendar planner (`q`) backed by `agy -p --output-format json --json-schema`.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::time::Duration as StdDuration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Offset, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::config::NlCommandConfig;
use crate::contacts::Contact;
use crate::models::{
    active_tz, format_utc_offset, now_local, secondary_tz, CalendarEvent, EventFormDraft,
    OooDeclineMode, RecurrencePreset, RsvpScope, RsvpStatus, WorkLocationType,
};
use crate::move_slots::other_human_attendee_count;

pub const MAX_CONTEXT_EVENTS: usize = 120;
pub const MAX_CONTEXT_CONTACTS: usize = 80;

const DEFAULT_NL_MODEL: &str = "gemini-4-carbon-low";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NlPlanResponse {
    #[serde(default)]
    pub clarification: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub actions: Vec<NlPlannedAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NlPlannedAction {
    Add {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        date: Option<String>,
        #[serde(default)]
        end_date: Option<String>,
        #[serde(default)]
        start_time: Option<String>,
        #[serde(default)]
        end_time: Option<String>,
        #[serde(default)]
        all_day: Option<bool>,
        #[serde(default)]
        is_ooo: Option<bool>,
        #[serde(default)]
        ooo_decline_mode: Option<String>,
        #[serde(default)]
        ooo_decline_message: Option<String>,
        #[serde(default)]
        recurrence: Option<String>,
        #[serde(default)]
        by_days: Option<Vec<String>>,
        #[serde(default)]
        custom_rrule: Option<String>,
        #[serde(default)]
        attendees: Option<Vec<String>>,
        #[serde(default)]
        location: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        attach_gvc: Option<bool>,
    },
    Modify {
        event_id: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        date: Option<String>,
        #[serde(default)]
        end_date: Option<String>,
        #[serde(default)]
        start_time: Option<String>,
        #[serde(default)]
        end_time: Option<String>,
        #[serde(default)]
        location: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        add_attendees: Option<Vec<String>>,
        #[serde(default)]
        remove_attendees: Option<Vec<String>>,
        #[serde(default)]
        recurrence: Option<String>,
        #[serde(default)]
        by_days: Option<Vec<String>>,
        #[serde(default)]
        custom_rrule: Option<String>,
    },
    Delete {
        event_id: String,
        #[serde(default)]
        scope: Option<String>,
    },
    Rsvp {
        event_id: String,
        status: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        note: Option<String>,
    },
    WorkLocation {
        #[serde(default)]
        date: Option<String>,
        location_type: String,
        #[serde(default)]
        label: Option<String>,
    },
}

/// JSON Schema passed to `agy --json-schema` matching [`NlPlanResponse`].
pub fn nl_plan_json_schema() -> &'static str {
    r#"{"type":"object","required":["summary","actions"],"properties":{"clarification":{"type":["string","null"]},"summary":{"type":"string"},"actions":{"type":"array","items":{"type":"object","required":["type"],"properties":{"type":{"type":"string","enum":["add","modify","delete","rsvp","work_location"]},"title":{"type":["string","null"]},"event_id":{"type":["string","null"]},"date":{"type":["string","null"]},"end_date":{"type":["string","null"]},"start_time":{"type":["string","null"]},"end_time":{"type":["string","null"]},"all_day":{"type":["boolean","null"]},"is_ooo":{"type":["boolean","null"]},"ooo_decline_mode":{"type":["string","null"]},"ooo_decline_message":{"type":["string","null"]},"recurrence":{"type":["string","null"]},"by_days":{"type":["array","null"],"items":{"type":"string"}},"custom_rrule":{"type":["string","null"]},"attendees":{"type":["array","null"],"items":{"type":"string"}},"add_attendees":{"type":["array","null"],"items":{"type":"string"}},"remove_attendees":{"type":["array","null"],"items":{"type":"string"}},"location":{"type":["string","null"]},"description":{"type":["string","null"]},"attach_gvc":{"type":["boolean","null"]},"scope":{"type":["string","null"]},"status":{"type":["string","null"]},"note":{"type":["string","null"]},"location_type":{"type":["string","null"]},"label":{"type":["string","null"]}}}}}}"#
}

/// Build the full calendar-aware prompt for `agy -p`.
pub fn build_nl_prompt(
    user_input: &str,
    events: &[CalendarEvent],
    selected_date: NaiveDate,
    selected_event_id: Option<&str>,
    contacts: &[Contact],
    user_email: Option<&str>,
) -> String {
    let now = now_local();
    let tz = active_tz();
    let tz_offset = format_utc_offset(now.offset().fix().local_minus_utc());

    let sec_line = match secondary_tz() {
        Some(sec) => {
            let sec_now = Utc::now().with_timezone(&sec);
            let sec_off = format_utc_offset(sec_now.offset().fix().local_minus_utc());
            format!(
                "{} ({sec_off}, current time {})",
                sec.name(),
                sec_now.format("%Y-%m-%d %H:%M (%A)")
            )
        }
        None => "none".to_string(),
    };

    // Context events in [selected_date - 7d, selected_date + 21d] + ALWAYS include [SELECTED]
    let win_start = selected_date - Duration::days(7);
    let win_end = selected_date + Duration::days(21);

    let mut ctx_events: Vec<(&CalendarEvent, bool, NaiveDate, u32)> = Vec::new();
    for ev in events {
        if ev.event_type == "workingLocation" {
            continue;
        }
        let is_sel = selected_event_id == Some(ev.id.as_str());
        let ev_date = ev.start_local().map(|dt| dt.date_naive()).or(ev.start_date);
        let Some(d) = ev_date else {
            continue;
        };
        if is_sel || (d >= win_start && d <= win_end) {
            ctx_events.push((ev, is_sel, d, ev.start_minutes(d)));
        }
    }
    ctx_events.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    ctx_events.truncate(MAX_CONTEXT_EVENTS);

    // Prioritize contacts matching tokens in user_input
    let tokens: Vec<String> = user_input
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '@')))
        .map(|tok| tok.trim_start_matches('@').to_ascii_lowercase())
        .filter(|tok| tok.len() >= 2)
        .collect();

    let mut matching_contacts: Vec<&Contact> = Vec::new();
    let mut other_contacts: Vec<&Contact> = Vec::new();
    for c in contacts {
        let email_l = c.email.to_ascii_lowercase();
        let name_l = c
            .name
            .as_deref()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let matched = tokens
            .iter()
            .any(|t| email_l.contains(t.as_str()) || name_l.contains(t.as_str()));
        if matched {
            matching_contacts.push(c);
        } else {
            other_contacts.push(c);
        }
    }
    let ordered_contacts: Vec<&Contact> = matching_contacts
        .into_iter()
        .chain(other_contacts)
        .take(MAX_CONTEXT_CONTACTS)
        .collect();

    let mut prompt = String::with_capacity(4096);
    prompt.push_str("You are a Google Calendar command planner. Translate the user's request into a JSON plan matching the provided schema.\n\n");
    prompt.push_str("## Context\n");
    prompt.push_str(&format!(
        "- Current local time: {} | Primary TZ: {} ({})\n",
        now.format("%Y-%m-%d %H:%M (%A)"),
        tz.name(),
        tz_offset
    ));
    prompt.push_str(&format!("- Secondary TZ: {sec_line}\n"));
    prompt.push_str(&format!(
        "- Selected date in UI: {}\n",
        selected_date.format("%Y-%m-%d (%A)")
    ));
    prompt.push_str(&format!(
        "- User email: {}\n\n",
        user_email.unwrap_or("unknown")
    ));

    prompt.push_str("## Loaded Calendar Events\n");
    if ctx_events.is_empty() {
        prompt.push_str("(none in window)\n");
    } else {
        for (ev, is_sel, d, _) in ctx_events {
            let sel_tag = if is_sel { " [SELECTED]" } else { "" };
            let guests: Vec<&str> = ev
                .attendees
                .iter()
                .filter(|a| {
                    !a.is_self
                        && !a.email.ends_with("@resource.calendar.google.com")
                        && !a.email.ends_with("@group.calendar.google.com")
                })
                .map(|a| a.email.as_str())
                .take(6)
                .collect();
            let guests_part = if guests.is_empty() {
                String::new()
            } else {
                format!(" | guests={}", guests.join(","))
            };
            let loc_part = ev
                .display_location()
                .map(|l| format!(" | loc={l}"))
                .unwrap_or_default();
            prompt.push_str(&format!(
                "- id={}{sel_tag} | {} {} | {} | rsvp={} recur={} ooo={}{guests_part}{loc_part}\n",
                ev.id,
                d.format("%Y-%m-%d (%a)"),
                ev.time_range_display(),
                ev.summary,
                ev.self_rsvp.as_api(),
                ev.is_recurring(),
                ev.event_type == "outOfOffice",
            ));
        }
    }

    prompt.push_str("\n## Known Contacts\n");
    if ordered_contacts.is_empty() {
        prompt.push_str("(none)\n");
    } else {
        for c in ordered_contacts {
            match c.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(name) => prompt.push_str(&format!("- {name} <{}>\n", c.email)),
                None => prompt.push_str(&format!("- {}\n", c.email)),
            }
        }
    }

    prompt.push_str("\n## Rules\n");
    prompt.push_str("1. Convert all dates (YYYY-MM-DD) and HH:MM 24-hour times into the Primary TZ (converting any cross-timezone mentions).\n");
    prompt.push_str("2. Resolve deictic references (\"this\", \"it\", \"selected\", or omitted event name) to the [SELECTED] event ID.\n");
    prompt.push_str("3. Never invent an event_id; copy exact IDs from Loaded Calendar Events. If an event is missing or ambiguous, set clarification and return actions: [].\n");
    prompt.push_str("4. On modify with a new start_time and no end_time/duration, preserve the original event duration.\n");
    prompt.push_str("5. On add, default date to Selected date in UI, default timed duration to 30m, and set is_ooo: true (and all_day: true if no hours given) for Out of Office requests.\n");
    prompt.push_str("6. Resolve @handle or person names using Known Contacts; if ambiguous or unknown, ask via clarification.\n");
    prompt.push_str("7. Support multi-event batch requests as multiple entries in actions.\n\n");
    prompt.push_str("## User Request\n");
    prompt.push_str(user_input.trim());
    prompt.push('\n');

    prompt
}

/// Invoke `agy -p` with verified flag ordering (`--output-format json --disable-slash-commands ... -p <prompt>`).
pub async fn invoke_agy_nl_planner(cfg: &NlCommandConfig, prompt: &str) -> Result<NlPlanResponse> {
    let mut cmd = Command::new(&cfg.binary);
    cmd.arg("--output-format")
        .arg("json")
        .arg("--disable-slash-commands");

    let model = cfg.model.as_deref().unwrap_or(DEFAULT_NL_MODEL).trim();
    if !model.is_empty() {
        cmd.arg("--model").arg(model);
    }
    if let Some(effort) = cfg
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.arg("--effort").arg(effort);
    }
    let timeout_secs = cfg.timeout_secs.max(5);
    cmd.arg("--print-timeout")
        .arg(format!("{timeout_secs}s"))
        .arg("--json-schema")
        .arg(nl_plan_json_schema())
        .arg("-p")
        .arg(prompt)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let output = tokio::time::timeout(StdDuration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| anyhow!("'{}' timed out after {timeout_secs}s", cfg.binary))?
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                anyhow!(
                    "'{}' not found on $PATH — install agy or set [nl_command] binary in config.toml",
                    cfg.binary
                )
            } else {
                anyhow!("failed to run '{}': {err}", cfg.binary)
            }
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        // Still try parsing structured error envelope from stdout if present
        if let Ok(parsed_err) = parse_agy_nl_output(&stdout) {
            return Ok(parsed_err);
        }
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        bail!(
            "'{}' exited with {}: {}",
            cfg.binary,
            output.status,
            detail.chars().take(240).collect::<String>()
        );
    }

    parse_agy_nl_output(&stdout)
}

/// Parse stdout from `agy --output-format json` (envelope with `structured_output`, `response`
/// string with optional markdown fences, or raw [`NlPlanResponse`] JSON).
pub fn parse_agy_nl_output(stdout: &str) -> Result<NlPlanResponse> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        bail!("empty output from agy");
    }
    let root: Value = serde_json::from_str(trimmed)
        .or_else(|_| {
            let sliced = extract_json_object_slice(trimmed)
                .ok_or_else(|| anyhow!("no JSON object found in agy output"))?;
            serde_json::from_str(sliced).context("invalid JSON in agy output")
        })
        .context("failed to parse agy JSON output")?;

    if let Some(status) = root.get("status").and_then(Value::as_str) {
        if !status.eq_ignore_ascii_case("SUCCESS") {
            let msg = root
                .get("error")
                .or_else(|| root.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            bail!("agy returned status {status}: {msg}");
        }
    }

    // 1. Prefer `structured_output` when present and non-null
    if let Some(so) = root.get("structured_output").filter(|v| !v.is_null()) {
        return serde_json::from_value(so.clone())
            .context("failed to decode structured_output as NlPlanResponse");
    }

    // 2. Fallback to `response` string (stripping optional ```json fences / slicing `{...}`)
    if let Some(resp_str) = root.get("response").and_then(Value::as_str) {
        let cleaned = strip_code_fences(resp_str);
        if let Ok(plan) = serde_json::from_str::<NlPlanResponse>(cleaned) {
            return Ok(plan);
        }
        if let Some(slice) = extract_json_object_slice(cleaned) {
            return serde_json::from_str(slice)
                .context("failed to decode response JSON slice as NlPlanResponse");
        }
        bail!("agy response did not contain a valid JSON plan");
    }

    // 3. Support raw NlPlanResponse JSON directly
    serde_json::from_value(root).context("failed to decode raw JSON as NlPlanResponse")
}

fn strip_code_fences(raw: &str) -> &str {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|i| &rest[i + 1..]).unwrap_or(rest);
        if let Some(end_idx) = after_lang.rfind("```") {
            return after_lang[..end_idx].trim();
        }
    }
    s
}

fn extract_json_object_slice(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end >= start {
        Some(&s[start..=end])
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Plan Resolution & Diff Building
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ResolvedNlAction {
    Add {
        draft: Box<EventFormDraft>,
    },
    Modify {
        draft: Box<EventFormDraft>,
    },
    Delete {
        event_id: String,
        delete_series: bool,
        summary: String,
    },
    Rsvp {
        event_id: String,
        status: RsvpStatus,
        scope: RsvpScope,
        note: Option<String>,
        summary: String,
    },
    WorkLocation {
        date: NaiveDate,
        location: WorkLocationType,
    },
}

impl ResolvedNlAction {
    pub fn into_event_form_draft(&self) -> Option<EventFormDraft> {
        match self {
            ResolvedNlAction::Add { draft } | ResolvedNlAction::Modify { draft } => {
                Some((**draft).clone())
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlannedActionItem {
    pub checked: bool,
    pub badge: &'static str,
    pub headline: String,
    pub details: Vec<String>,
    pub guest_count: usize,
    pub action: ResolvedNlAction,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedNlPlan {
    pub clarification: Option<String>,
    pub summary: String,
    pub warnings: Vec<String>,
    pub items: Vec<PlannedActionItem>,
}

/// Validate and resolve an [`NlPlanResponse`] against live cached events into executable drafts & diffs.
pub fn resolve_nl_plan(
    plan: NlPlanResponse,
    events: &[CalendarEvent],
    selected_date: NaiveDate,
    user_email: Option<&str>,
) -> ResolvedNlPlan {
    let mut out = ResolvedNlPlan {
        clarification: plan.clarification.filter(|s| !s.trim().is_empty()),
        summary: plan.summary,
        warnings: Vec::new(),
        items: Vec::new(),
    };

    for act in plan.actions {
        match act {
            NlPlannedAction::Add {
                title,
                date,
                end_date,
                start_time,
                end_time,
                all_day,
                is_ooo,
                ooo_decline_mode,
                ooo_decline_message,
                recurrence,
                by_days,
                custom_rrule,
                attendees,
                location,
                description,
                attach_gvc,
            } => {
                let ooo = is_ooo.unwrap_or(false);
                let target_date = date
                    .as_deref()
                    .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
                    .unwrap_or(selected_date);

                let mut draft = if ooo {
                    EventFormDraft::new_ooo_for_date(target_date)
                } else {
                    EventFormDraft::new_for_date(target_date, false)
                };

                if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                    draft.title = t.trim().to_string();
                } else if !ooo {
                    draft.title = "(No title)".to_string();
                }

                draft.date_str = target_date.format("%Y-%m-%d").to_string();
                draft.end_date_str = end_date
                    .as_deref()
                    .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
                    .unwrap_or(target_date)
                    .format("%Y-%m-%d")
                    .to_string();

                let is_all_day = all_day.unwrap_or(ooo && start_time.is_none());
                if is_all_day {
                    draft.start_time_str = "00:00".to_string();
                    draft.end_time_str = if ooo {
                        "23:59".to_string()
                    } else {
                        "24:00".to_string()
                    };
                } else {
                    if let Some(ref st) = start_time {
                        draft.start_time_str = st.trim().to_string();
                    }
                    if let Some(ref et) = end_time {
                        draft.end_time_str = et.trim().to_string();
                    } else if let Some(ref st) = start_time {
                        if let Some(et_30) = add_minutes_hhmm(st, 30) {
                            draft.end_time_str = et_30;
                        }
                    }
                }

                if ooo {
                    if let Some(ref mode_str) = ooo_decline_mode {
                        let m = parse_ooo_mode(mode_str);
                        draft.ooo_auto_decline = m != OooDeclineMode::DeclineNone;
                        draft.ooo_decline_mode = m;
                    }
                    if let Some(msg) = ooo_decline_message.filter(|s| !s.trim().is_empty()) {
                        draft.ooo_decline_message = msg.trim().to_string();
                    }
                } else {
                    apply_nl_recurrence(
                        &mut draft,
                        recurrence.as_deref(),
                        by_days.as_deref(),
                        custom_rrule.as_deref(),
                    );
                    if let Some(atts) = attendees {
                        let clean: Vec<String> = atts
                            .into_iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        draft.attendees_str = clean.join(", ");
                    }
                    if let Some(loc) = location {
                        draft.location = loc.trim().to_string();
                    }
                    if let Some(desc) = description {
                        draft.description = desc.trim().to_string();
                    }
                    if let Some(gvc) = attach_gvc {
                        draft.attach_gvc = gvc;
                    }
                }

                let guest_count = count_csv_guests(&draft.attendees_str, user_email);
                let mut details = vec![format!(
                    "{} {}–{}",
                    draft.date_str, draft.start_time_str, draft.end_time_str
                )];
                if let Some(rrule) = draft.effective_rrule() {
                    details.push(format!("Repeat → {rrule}"));
                }
                if !draft.attendees_str.is_empty() {
                    details.push(format!("Guests: {}", draft.attendees_str));
                }
                if !draft.location.is_empty() {
                    details.push(format!("Location: {}", draft.location));
                }

                out.items.push(PlannedActionItem {
                    checked: true,
                    badge: if ooo { "OOO" } else { "ADD" },
                    headline: draft.title.clone(),
                    details,
                    guest_count,
                    action: ResolvedNlAction::Add {
                        draft: Box::new(draft),
                    },
                });
            }
            NlPlannedAction::Modify {
                event_id,
                scope,
                title,
                date,
                end_date,
                start_time,
                end_time,
                location,
                description,
                add_attendees,
                remove_attendees,
                recurrence,
                by_days,
                custom_rrule,
            } => {
                let Some(ev) = events.iter().find(|e| e.id == event_id) else {
                    out.warnings.push(format!(
                        "Skipped modify: event ID `{event_id}` not found in cache"
                    ));
                    continue;
                };
                let all_events = scope
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("all_events"));
                let mut draft = EventFormDraft::from_event(ev, all_events);
                let orig_dur_mins = compute_event_duration_mins(ev).unwrap_or(30);
                let mut details: Vec<String> = Vec::new();

                if let Some(new_t) = title.filter(|s| !s.trim().is_empty()) {
                    if new_t.trim() != ev.summary {
                        details.push(format!("Title: '{}' → '{}'", ev.summary, new_t.trim()));
                    }
                    draft.title = new_t.trim().to_string();
                }

                let old_sched = format!(
                    "{} {}–{}",
                    draft.date_str, draft.start_time_str, draft.end_time_str
                );
                let mut time_changed = false;
                if let Some(ref d_str) = date {
                    if NaiveDate::parse_from_str(d_str.trim(), "%Y-%m-%d").is_ok() {
                        draft.date_str = d_str.trim().to_string();
                        if end_date.is_none() {
                            draft.end_date_str = draft.date_str.clone();
                        }
                        time_changed = true;
                    }
                }
                if let Some(ref ed_str) = end_date {
                    if NaiveDate::parse_from_str(ed_str.trim(), "%Y-%m-%d").is_ok() {
                        draft.end_date_str = ed_str.trim().to_string();
                        time_changed = true;
                    }
                }
                if let Some(ref st) = start_time {
                    draft.start_time_str = st.trim().to_string();
                    time_changed = true;
                    if end_time.is_none() {
                        if let Some(et) = add_minutes_hhmm(st, orig_dur_mins) {
                            draft.end_time_str = et;
                        }
                    }
                }
                if let Some(ref et) = end_time {
                    draft.end_time_str = et.trim().to_string();
                    time_changed = true;
                }
                if time_changed {
                    let new_sched = format!(
                        "{} {}–{}",
                        draft.date_str, draft.start_time_str, draft.end_time_str
                    );
                    details.push(format!("{old_sched} → {new_sched}"));
                }

                if let Some(loc) = location {
                    draft.location = loc.trim().to_string();
                    details.push(format!("Location → {}", draft.location));
                }
                if let Some(desc) = description {
                    draft.description = desc.trim().to_string();
                }

                // Add / remove attendees
                if add_attendees.is_some() || remove_attendees.is_some() {
                    let mut list: Vec<String> = draft
                        .attendees_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if let Some(rem) = remove_attendees {
                        let rem_set: HashSet<String> =
                            rem.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
                        list.retain(|e| !rem_set.contains(&e.to_ascii_lowercase()));
                        if !rem.is_empty() {
                            details.push(format!("Remove guests: {}", rem.join(", ")));
                        }
                    }
                    if let Some(add) = add_attendees {
                        let mut added = Vec::new();
                        for a in add {
                            let clean = a.trim();
                            if !clean.is_empty()
                                && !list.iter().any(|e| e.eq_ignore_ascii_case(clean))
                            {
                                list.push(clean.to_string());
                                added.push(clean.to_string());
                            }
                        }
                        if !added.is_empty() {
                            details.push(format!("Add guests: {}", added.join(", ")));
                        }
                    }
                    draft.attendees_str = list.join(", ");
                }

                if recurrence.is_some() || by_days.is_some() || custom_rrule.is_some() {
                    apply_nl_recurrence(
                        &mut draft,
                        recurrence.as_deref(),
                        by_days.as_deref(),
                        custom_rrule.as_deref(),
                    );
                    let r_disp = draft
                        .effective_rrule()
                        .unwrap_or_else(|| "none".to_string());
                    details.push(format!("Repeat → {r_disp}"));
                }
                if all_events {
                    details.push("Scope: All events in series".to_string());
                }

                let guest_count = count_csv_guests(&draft.attendees_str, user_email)
                    .max(other_human_attendee_count(ev, user_email));
                out.items.push(PlannedActionItem {
                    checked: true,
                    badge: "EDIT",
                    headline: draft.title.clone(),
                    details,
                    guest_count,
                    action: ResolvedNlAction::Modify {
                        draft: Box::new(draft),
                    },
                });
            }
            NlPlannedAction::Delete { event_id, scope } => {
                let Some(ev) = events.iter().find(|e| e.id == event_id) else {
                    out.warnings.push(format!(
                        "Skipped delete: event ID `{event_id}` not found in cache"
                    ));
                    continue;
                };
                let delete_series = scope
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("all_events"));
                let scope_lbl = if delete_series {
                    "All events in series"
                } else {
                    "This event only"
                };
                let guest_count = other_human_attendee_count(ev, user_email);
                out.items.push(PlannedActionItem {
                    checked: true,
                    badge: "DEL",
                    headline: ev.summary.clone(),
                    details: vec![format!("{} · Scope: {scope_lbl}", ev.time_range_display())],
                    guest_count,
                    action: ResolvedNlAction::Delete {
                        event_id: ev.id.clone(),
                        delete_series,
                        summary: ev.summary.clone(),
                    },
                });
            }
            NlPlannedAction::Rsvp {
                event_id,
                status,
                scope,
                note,
            } => {
                let Some(ev) = events.iter().find(|e| e.id == event_id) else {
                    out.warnings.push(format!(
                        "Skipped RSVP: event ID `{event_id}` not found in cache"
                    ));
                    continue;
                };
                let rsvp_status = match status.trim().to_ascii_lowercase().as_str() {
                    "accepted" | "yes" => RsvpStatus::Accepted,
                    "tentative" | "maybe" => RsvpStatus::Tentative,
                    "declined" | "no" => RsvpStatus::Declined,
                    _ => {
                        out.warnings.push(format!(
                            "Skipped RSVP for '{}': invalid status `{status}`",
                            ev.summary
                        ));
                        continue;
                    }
                };
                let rsvp_scope = match scope
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref()
                {
                    Some("all_events" | "all") => RsvpScope::AllEvents,
                    Some("this_and_following" | "following") => RsvpScope::ThisAndFollowing,
                    _ => RsvpScope::ThisInstance,
                };
                let clean_note = note.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                let mut details = vec![format!(
                    "Status → {} · Scope: {:?}",
                    rsvp_status.label(),
                    rsvp_scope
                )];
                if let Some(ref n) = clean_note {
                    details.push(format!("Note: \"{n}\""));
                }
                out.items.push(PlannedActionItem {
                    checked: true,
                    badge: "RSVP",
                    headline: ev.summary.clone(),
                    details,
                    guest_count: other_human_attendee_count(ev, user_email),
                    action: ResolvedNlAction::Rsvp {
                        event_id: ev.id.clone(),
                        status: rsvp_status,
                        scope: rsvp_scope,
                        note: clean_note,
                        summary: ev.summary.clone(),
                    },
                });
            }
            NlPlannedAction::WorkLocation {
                date,
                location_type,
                label,
            } => {
                let d = date
                    .as_deref()
                    .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
                    .unwrap_or(selected_date);
                let lbl = label.unwrap_or_default().trim().to_string();
                let loc = match location_type.trim().to_ascii_lowercase().as_str() {
                    "home" | "homeoffice" => WorkLocationType::Home,
                    "office" | "officelocation" => WorkLocationType::Office(lbl),
                    _ => WorkLocationType::Custom(lbl),
                };
                out.items.push(PlannedActionItem {
                    checked: true,
                    badge: "LOC",
                    headline: loc.badge_text(),
                    details: vec![format!("Date: {}", d.format("%a %b %-d, %Y"))],
                    guest_count: 0,
                    action: ResolvedNlAction::WorkLocation {
                        date: d,
                        location: loc,
                    },
                });
            }
        }
    }

    out
}

fn compute_event_duration_mins(ev: &CalendarEvent) -> Option<u32> {
    let s = DateTime::parse_from_rfc3339(ev.start_rfc3339.as_deref()?).ok()?;
    let e = DateTime::parse_from_rfc3339(ev.end_rfc3339.as_deref()?).ok()?;
    let mins = (e - s).num_minutes();
    if mins > 0 {
        Some(mins as u32)
    } else {
        None
    }
}

fn add_minutes_hhmm(start_hhmm: &str, delta_mins: u32) -> Option<String> {
    let t = NaiveTime::parse_from_str(start_hhmm.trim(), "%H:%M").ok()?;
    let total = t.hour() * 60 + t.minute() + delta_mins;
    if total >= 1440 {
        Some("23:59".to_string())
    } else {
        Some(format!("{:02}:{:02}", total / 60, total % 60))
    }
}

fn parse_ooo_mode(s: &str) -> OooDeclineMode {
    match s.trim().to_ascii_lowercase().as_str() {
        "none" | "declinenone" | "dont_decline" => OooDeclineMode::DeclineNone,
        "only_new" | "onlynew" | "declineonlynewconflictinginvitations" => OooDeclineMode::OnlyNew,
        _ => OooDeclineMode::NewAndExisting,
    }
}

fn apply_nl_recurrence(
    draft: &mut EventFormDraft,
    recurrence: Option<&str>,
    by_days: Option<&[String]>,
    custom_rrule: Option<&str>,
) {
    if let Some(rec) = recurrence {
        draft.recurrence_preset = match rec.trim().to_ascii_lowercase().as_str() {
            "" | "none" => RecurrencePreset::None,
            "daily" => RecurrencePreset::Daily,
            "every_weekday" | "weekdays" => RecurrencePreset::EveryWeekday,
            "weekly" => RecurrencePreset::Weekly,
            "biweekly" => RecurrencePreset::Biweekly,
            "monthly" => RecurrencePreset::Monthly,
            "custom" => RecurrencePreset::Custom(custom_rrule.unwrap_or("").to_string()),
            other => RecurrencePreset::Custom(other.to_string()),
        };
    }
    if let Some(days) = by_days {
        let mut mask = [false; 7];
        for d in days {
            let code = d.trim().to_ascii_uppercase();
            let idx = match code.as_str() {
                "MO" | "MON" | "MONDAY" => Some(0),
                "TU" | "TUE" | "TUESDAY" => Some(1),
                "WE" | "WED" | "WEDNESDAY" => Some(2),
                "TH" | "THU" | "THURSDAY" => Some(3),
                "FR" | "FRI" | "FRIDAY" => Some(4),
                "SA" | "SAT" | "SATURDAY" => Some(5),
                "SU" | "SUN" | "SUNDAY" => Some(6),
                _ => None,
            };
            if let Some(i) = idx {
                mask[i] = true;
            }
        }
        if mask.iter().any(|&b| b) {
            draft.by_days = mask;
        }
    }
    if let Some(custom) = custom_rrule.map(str::trim).filter(|s| !s.is_empty()) {
        draft.custom_rrule = custom.to_string();
        if matches!(draft.recurrence_preset, RecurrencePreset::None) {
            draft.recurrence_preset = RecurrencePreset::Custom(custom.to_string());
        }
    }
}

fn count_csv_guests(csv: &str, user_email: Option<&str>) -> usize {
    let self_l = user_email.map(|s| s.trim().to_ascii_lowercase());
    let mut seen = HashSet::new();
    for tok in csv.split(',') {
        let clean = tok.trim().to_ascii_lowercase();
        if !clean.is_empty() && self_l.as_deref() != Some(clean.as_str()) {
            seen.insert(clean);
        }
    }
    seen.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contacts::ContactRankTier;
    use crate::models::{set_active_tz, Attendee};

    fn make_ev(id: &str, start: &str, end: &str, summary: &str) -> CalendarEvent {
        CalendarEvent {
            id: id.to_string(),
            ical_uid: None,
            summary: summary.to_string(),
            description: None,
            location: Some("Conf Room B".to_string()),
            start_rfc3339: Some(start.to_string()),
            end_rfc3339: Some(end.to_string()),
            start_date: None,
            end_date: None,
            all_day: false,
            event_type: "default".to_string(),
            work_location: None,
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: None,
            recurrence_rules: Vec::new(),
            hangout_link: None,
            html_link: None,
            self_rsvp: RsvpStatus::Accepted,
            is_organizer: true,
            organizer_email: Some("me@example.com".to_string()),
            attendees: vec![Attendee {
                email: "alice@example.com".to_string(),
                display_name: Some("Alice".to_string()),
                response_status: RsvpStatus::Accepted,
                is_self: false,
                is_organizer: false,
                optional: false,
                comment: None,
            }],
            conference_rooms: Vec::new(),
            conference_room_emails: Vec::new(),
            attachments: Vec::new(),
            html_links: Vec::new(),
            color_id: None,
            visibility: None,
            guests_can_modify: true,
            transparency: None,
        }
    }

    #[test]
    fn build_nl_prompt_includes_selected_outside_window_and_prioritizes_contacts() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let sel_date = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();

        let far_selected = make_ev(
            "far_ev",
            "2026-10-01T09:00:00-07:00",
            "2026-10-01T10:00:00-07:00",
            "Quarterly Planning",
        );
        let in_win = make_ev(
            "win_ev",
            "2026-07-16T11:00:00-07:00",
            "2026-07-16T11:30:00-07:00",
            "Standup",
        );
        let out_unselected = make_ev(
            "drop_ev",
            "2026-12-01T11:00:00-08:00",
            "2026-12-01T12:00:00-08:00",
            "Far Future",
        );

        let contacts = vec![
            Contact {
                name: Some("Zoe".to_string()),
                email: "zoe@example.com".to_string(),
                frequency: 5,
                tier: ContactRankTier::CalendarHistory,
            },
            Contact {
                name: Some("Bob".to_string()),
                email: "bob@example.com".to_string(),
                frequency: 1,
                tier: ContactRankTier::GoogleContacts,
            },
        ];

        let prompt = build_nl_prompt(
            "Invite @bob to this meeting",
            &[out_unselected, in_win, far_selected],
            sel_date,
            Some("far_ev"),
            &contacts,
            Some("me@example.com"),
        );

        assert!(prompt.contains("id=far_ev [SELECTED]"));
        assert!(prompt.contains("id=win_ev"));
        assert!(!prompt.contains("id=drop_ev"));
        let bob_pos = prompt.find("Bob <bob@example.com>").unwrap();
        let zoe_pos = prompt.find("Zoe <zoe@example.com>").unwrap();
        assert!(bob_pos < zoe_pos, "matching contact should be prioritized");
    }

    #[test]
    fn parse_agy_nl_output_handles_envelopes_fences_raw_and_errors() {
        // 1. structured_output envelope
        let env_so = r#"{"status":"SUCCESS","structured_output":{"summary":"Add sync","actions":[{"type":"add","title":"Sync","date":"2026-07-15","start_time":"14:00"}]}}"#;
        let p1 = parse_agy_nl_output(env_so).unwrap();
        assert_eq!(p1.summary, "Add sync");
        assert_eq!(p1.actions.len(), 1);

        // 2. response string with markdown code fences
        let env_resp = r#"{"status":"SUCCESS","response":"Here is your plan:\n```json\n{\"summary\":\"Decline\",\"actions\":[{\"type\":\"rsvp\",\"event_id\":\"e1\",\"status\":\"declined\"}]}\n```"}"#;
        let p2 = parse_agy_nl_output(env_resp).unwrap();
        assert_eq!(p2.summary, "Decline");
        assert_eq!(p2.actions.len(), 1);

        // 3. raw NlPlanResponse
        let raw = r#"{"clarification":"Which Bob?","summary":"","actions":[]}"#;
        let p3 = parse_agy_nl_output(raw).unwrap();
        assert_eq!(p3.clarification.as_deref(), Some("Which Bob?"));

        // 4. error status
        let err = r#"{"status":"ERROR","error":"quota exceeded"}"#;
        assert!(parse_agy_nl_output(err).is_err());
    }

    #[test]
    fn resolve_nl_plan_handles_all_action_types_duration_preserve_and_warnings() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let sel_date = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let existing = make_ev(
            "e1",
            "2026-07-15T10:00:00-07:00",
            "2026-07-15T11:30:00-07:00",
            "Design Sync",
        );

        let plan = NlPlanResponse {
            clarification: None,
            summary: "Batch update".to_string(),
            actions: vec![
                NlPlannedAction::Add {
                    title: Some("Coffee Chat".to_string()),
                    date: None,
                    end_date: None,
                    start_time: Some("15:00".to_string()),
                    end_time: None, // defaults +30m -> 15:30
                    all_day: None,
                    is_ooo: None,
                    ooo_decline_mode: None,
                    ooo_decline_message: None,
                    recurrence: Some("weekly".to_string()),
                    by_days: Some(vec!["MO".to_string(), "WE".to_string()]),
                    custom_rrule: None,
                    attendees: Some(vec!["bob@example.com".to_string()]),
                    location: None,
                    description: None,
                    attach_gvc: Some(true),
                },
                NlPlannedAction::Modify {
                    event_id: "e1".to_string(),
                    scope: None,
                    title: None,
                    date: None,
                    end_date: None,
                    start_time: Some("13:00".to_string()),
                    end_time: None, // preserves 90m -> 14:30!
                    location: None,
                    description: None,
                    add_attendees: Some(vec!["carol@example.com".to_string()]),
                    remove_attendees: Some(vec!["alice@example.com".to_string()]),
                    recurrence: None,
                    by_days: None,
                    custom_rrule: None,
                },
                NlPlannedAction::Delete {
                    event_id: "missing_id".to_string(),
                    scope: None,
                },
                NlPlannedAction::Rsvp {
                    event_id: "e1".to_string(),
                    status: "declined".to_string(),
                    scope: Some("this_and_following".to_string()),
                    note: Some("Out traveling".to_string()),
                },
                NlPlannedAction::WorkLocation {
                    date: Some("2026-07-16".to_string()),
                    location_type: "home".to_string(),
                    label: None,
                },
            ],
        };

        let resolved = resolve_nl_plan(plan, &[existing], sel_date, Some("me@example.com"));
        assert_eq!(resolved.warnings.len(), 1); // missing_id warned
        assert_eq!(resolved.items.len(), 4);

        // Add item defaulted +30m and recurrence
        if let ResolvedNlAction::Add { ref draft } = resolved.items[0].action {
            assert_eq!(draft.start_time_str, "15:00");
            assert_eq!(draft.end_time_str, "15:30");
            assert_eq!(
                draft.effective_rrule().as_deref(),
                Some("RRULE:FREQ=WEEKLY;BYDAY=MO,WE")
            );
        } else {
            panic!("expected Add");
        }

        // Modify preserved 90m duration and updated guests
        if let ResolvedNlAction::Modify { ref draft } = resolved.items[1].action {
            assert_eq!(draft.start_time_str, "13:00");
            assert_eq!(draft.end_time_str, "14:30");
            assert_eq!(draft.attendees_str, "carol@example.com");
        } else {
            panic!("expected Modify");
        }

        assert_eq!(resolved.items[2].badge, "RSVP");
        assert_eq!(resolved.items[3].badge, "LOC");
    }
}
