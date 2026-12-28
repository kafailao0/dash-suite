//! Google People API contacts adapter & ranked contact autocomplete for attendees and `@`-mentions.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use dash_auth::{TokenManager, SCOPE_CONTACTS_OTHER_READONLY, SCOPE_CONTACTS_READONLY};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::models::CalendarEvent;

const PEOPLE_CONNECTIONS_URL: &str = "https://people.googleapis.com/v1/people/me/connections";
const PEOPLE_OTHER_CONTACTS_URL: &str = "https://people.googleapis.com/v1/otherContacts";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ContactRankTier {
    CurrentEvent = 0,
    CalendarHistory = 1,
    GoogleContacts = 2,
    OtherContacts = 3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub name: Option<String>,
    pub email: String,
    pub frequency: u32,
    pub tier: ContactRankTier,
}

impl Contact {
    pub fn display_label(&self) -> String {
        match self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(n) => format!("{n} <{}>", self.email),
            None => self.email.clone(),
        }
    }

    pub fn mention_handle(&self) -> String {
        self.email.clone()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionsResponse {
    #[serde(default)]
    connections: Vec<PersonEntry>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OtherContactsResponse {
    #[serde(default)]
    other_contacts: Vec<PersonEntry>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersonEntry {
    #[serde(default)]
    names: Vec<PersonName>,
    #[serde(default)]
    email_addresses: Vec<PersonEmail>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersonName {
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PersonEmail {
    #[serde(default)]
    value: Option<String>,
}

fn is_excluded_calendar_email(email: &str) -> bool {
    let lower = email.trim().to_ascii_lowercase();
    lower.is_empty()
        || !lower.contains('@')
        || lower.ends_with("@resource.calendar.google.com")
        || lower.ends_with("@group.calendar.google.com")
}

/// Optional Google People API v1 client (`connections` + `otherContacts`).
#[derive(Debug, Clone)]
pub struct PeopleClient {
    http: reqwest::Client,
    tokens: Arc<TokenManager>,
    enabled: bool,
}

impl PeopleClient {
    pub fn new(tokens: Arc<TokenManager>, enabled: bool) -> Self {
        let http = reqwest::Client::builder()
            .gzip(true)
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            tokens,
            enabled,
        }
    }

    /// Fetch Google Contacts + Other Contacts. Gracefully returns empty if disabled or scopes missing.
    pub async fn fetch_contacts(&self) -> Result<Vec<Contact>> {
        if !self.enabled {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if self.tokens.has_scope(SCOPE_CONTACTS_READONLY).await {
            if let Ok(conns) = self.fetch_connections().await {
                out.extend(conns);
            }
        }
        if self.tokens.has_scope(SCOPE_CONTACTS_OTHER_READONLY).await {
            if let Ok(others) = self.fetch_other_contacts().await {
                out.extend(others);
            }
        }
        Ok(out)
    }

    async fn fetch_connections(&self) -> Result<Vec<Contact>> {
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..8 {
            let mut url = Url::parse(PEOPLE_CONNECTIONS_URL)?;
            {
                let mut qp = url.query_pairs_mut();
                qp.append_pair("personFields", "names,emailAddresses");
                qp.append_pair("pageSize", "200");
                if let Some(ref pt) = page_token {
                    qp.append_pair("pageToken", pt);
                }
            }
            let token = self.tokens.access_token().await?;
            let resp = self
                .http
                .get(url)
                .bearer_auth(&token)
                .send()
                .await
                .context("People API connections request failed")?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                bail!("People API connections error ({st}): {txt}");
            }
            let parsed: ConnectionsResponse = resp.json().await?;
            for p in parsed.connections {
                push_person(p, ContactRankTier::GoogleContacts, &mut out);
            }
            page_token = parsed.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    async fn fetch_other_contacts(&self) -> Result<Vec<Contact>> {
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..8 {
            let mut url = Url::parse(PEOPLE_OTHER_CONTACTS_URL)?;
            {
                let mut qp = url.query_pairs_mut();
                qp.append_pair("readMask", "names,emailAddresses");
                qp.append_pair("pageSize", "200");
                if let Some(ref pt) = page_token {
                    qp.append_pair("pageToken", pt);
                }
            }
            let token = self.tokens.access_token().await?;
            let resp = self
                .http
                .get(url)
                .bearer_auth(&token)
                .send()
                .await
                .context("People API otherContacts request failed")?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                bail!("People API otherContacts error ({st}): {txt}");
            }
            let parsed: OtherContactsResponse = resp.json().await?;
            for p in parsed.other_contacts {
                push_person(p, ContactRankTier::OtherContacts, &mut out);
            }
            page_token = parsed.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(out)
    }
}

fn push_person(person: PersonEntry, tier: ContactRankTier, out: &mut Vec<Contact>) {
    let name = person
        .names
        .into_iter()
        .find_map(|n| n.display_name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    for em in person.email_addresses {
        if let Some(raw) = em.value {
            let email = raw.trim().to_string();
            if !is_excluded_calendar_email(&email) {
                out.push(Contact {
                    name: name.clone(),
                    email,
                    frequency: 0,
                    tier,
                });
            }
        }
    }
}

/// Merged, ranked contact directory combining Google Contacts, Other Contacts,
/// cached calendar event history, and the currently selected event's participants.
#[derive(Debug, Clone, Default)]
pub struct ContactDirectory {
    remote_contacts: Vec<Contact>,
}

impl ContactDirectory {
    pub fn set_remote_contacts(&mut self, contacts: Vec<Contact>) {
        self.remote_contacts = contacts;
    }

    pub fn remote_contacts(&self) -> &[Contact] {
        &self.remote_contacts
    }

    /// Build a deduplicated, ranked list of contacts:
    /// 1. Current event's organizer & attendees
    /// 2. Cached calendar event attendee frequency
    /// 3. Google Contacts
    /// 4. Other Contacts
    pub fn ranked_contacts(
        &self,
        cached_events: &[CalendarEvent],
        current_event: Option<&CalendarEvent>,
    ) -> Vec<Contact> {
        let mut by_email: HashMap<String, Contact> = HashMap::new();

        // Start with remote contacts
        for c in &self.remote_contacts {
            if is_excluded_calendar_email(&c.email) {
                continue;
            }
            let key = c.email.to_ascii_lowercase();
            by_email
                .entry(key)
                .and_modify(|existing| {
                    if c.tier < existing.tier {
                        existing.tier = c.tier;
                    }
                    if existing.name.is_none() && c.name.is_some() {
                        existing.name = c.name.clone();
                    }
                })
                .or_insert_with(|| c.clone());
        }

        // Merge cached calendar events attendees & organizers
        for ev in cached_events {
            if let Some(org) = ev.organizer_email.as_deref() {
                if !is_excluded_calendar_email(org) {
                    let key = org.trim().to_ascii_lowercase();
                    by_email
                        .entry(key)
                        .and_modify(|e| {
                            e.frequency += 1;
                            if e.tier > ContactRankTier::CalendarHistory {
                                e.tier = ContactRankTier::CalendarHistory;
                            }
                        })
                        .or_insert_with(|| Contact {
                            name: None,
                            email: org.trim().to_string(),
                            frequency: 1,
                            tier: ContactRankTier::CalendarHistory,
                        });
                }
            }
            for att in &ev.attendees {
                if is_excluded_calendar_email(&att.email) {
                    continue;
                }
                let key = att.email.trim().to_ascii_lowercase();
                by_email
                    .entry(key)
                    .and_modify(|e| {
                        e.frequency += 1;
                        if e.tier > ContactRankTier::CalendarHistory {
                            e.tier = ContactRankTier::CalendarHistory;
                        }
                        if e.name.is_none() && att.display_name.is_some() {
                            e.name = att.display_name.clone();
                        }
                    })
                    .or_insert_with(|| Contact {
                        name: att.display_name.clone(),
                        email: att.email.trim().to_string(),
                        frequency: 1,
                        tier: ContactRankTier::CalendarHistory,
                    });
            }
        }

        // Promote current event's organizer & attendees to tier 0
        if let Some(cur) = current_event {
            let mut cur_emails: Vec<(String, Option<String>)> = Vec::new();
            if let Some(org) = cur.organizer_email.as_deref() {
                if !is_excluded_calendar_email(org) {
                    cur_emails.push((org.trim().to_string(), None));
                }
            }
            for att in &cur.attendees {
                if !is_excluded_calendar_email(&att.email) {
                    cur_emails.push((att.email.trim().to_string(), att.display_name.clone()));
                }
            }
            for (email, name) in cur_emails {
                let key = email.to_ascii_lowercase();
                by_email
                    .entry(key)
                    .and_modify(|e| {
                        e.tier = ContactRankTier::CurrentEvent;
                        if e.name.is_none() && name.is_some() {
                            e.name = name.clone();
                        }
                    })
                    .or_insert_with(|| Contact {
                        name,
                        email,
                        frequency: 1,
                        tier: ContactRankTier::CurrentEvent,
                    });
            }
        }

        let mut list: Vec<Contact> = by_email.into_values().collect();
        list.sort_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| b.frequency.cmp(&a.frequency))
                .then_with(|| {
                    a.email
                        .to_ascii_lowercase()
                        .cmp(&b.email.to_ascii_lowercase())
                })
        });
        list
    }
}

/// Interactive dropdown autocomplete state for both comma-separated Attendees inputs
/// and `@`-mention text fields.
#[derive(Debug, Clone, Default)]
pub struct ContactAutocomplete {
    pub suggestions: Vec<Contact>,
    pub selected: usize,
    pub dismissed: bool,
}

impl ContactAutocomplete {
    pub fn clear(&mut self) {
        self.suggestions.clear();
        self.selected = 0;
        self.dismissed = false;
    }

    pub fn dismiss(&mut self) {
        self.suggestions.clear();
        self.selected = 0;
        self.dismissed = true;
    }

    pub fn is_visible(&self) -> bool {
        !self.dismissed && !self.suggestions.is_empty()
    }

    pub fn move_next(&mut self) {
        if !self.suggestions.is_empty() {
            self.selected = (self.selected + 1) % self.suggestions.len();
        }
    }

    pub fn move_prev(&mut self) {
        if !self.suggestions.is_empty() {
            self.selected = (self.selected + self.suggestions.len() - 1) % self.suggestions.len();
        }
    }

    pub fn selected_contact(&self) -> Option<&Contact> {
        self.suggestions.get(self.selected)
    }

    /// Update suggestions for a comma-separated Attendees field (token after the last `,`).
    pub fn update_for_attendees(&mut self, full_text: &str, directory: &[Contact]) {
        self.dismissed = false;
        let existing: HashSet<String> = full_text
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let token = extract_attendee_token(full_text).trim();
        if token.is_empty() {
            self.suggestions.clear();
            self.selected = 0;
            return;
        }
        let q = token.to_ascii_lowercase();
        self.suggestions = directory
            .iter()
            .filter(|c| !existing.contains(&c.email.to_ascii_lowercase()))
            .filter(|c| {
                c.email.to_ascii_lowercase().contains(&q)
                    || c.name
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
            })
            .take(6)
            .cloned()
            .collect();
        self.selected = 0;
    }

    /// Update suggestions for an `@`-mention query immediately before `cursor_char_idx` in `line`.
    pub fn update_for_at_mention(
        &mut self,
        line: &str,
        cursor_char_idx: usize,
        directory: &[Contact],
    ) {
        self.dismissed = false;
        let Some((_, query)) = extract_at_mention_token(line, cursor_char_idx) else {
            self.suggestions.clear();
            self.selected = 0;
            return;
        };
        let q = query.to_ascii_lowercase();
        self.suggestions = directory
            .iter()
            .filter(|c| {
                q.is_empty()
                    || c.email.to_ascii_lowercase().contains(&q)
                    || c.name
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
            })
            .take(6)
            .cloned()
            .collect();
        self.selected = 0;
    }
}

/// Extract the active token after the last `,` in a comma-separated attendees string.
pub fn extract_attendee_token(text: &str) -> &str {
    match text.rfind(',') {
        Some(idx) => &text[idx + 1..],
        None => text,
    }
}

/// Apply an attendee completion by replacing the token after the last `,` with `<email>, `.
pub fn apply_attendee_completion(text: &str, email: &str) -> String {
    match text.rfind(',') {
        Some(idx) => {
            let prefix = text[..=idx].trim_end();
            format!("{prefix} {email}, ")
        }
        None => format!("{email}, "),
    }
}

/// Detect an `@<query>` mention immediately before `cursor_char_idx` in `line`.
/// Returns `(at_char_index, query_slice)` when valid (preceded by start-of-line or whitespace).
pub fn extract_at_mention_token(line: &str, cursor_char_idx: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = line.chars().collect();
    let end = cursor_char_idx.min(chars.len());
    let mut i = end;
    while i > 0 {
        let ch = chars[i - 1];
        if ch.is_whitespace() {
            return None;
        }
        if ch == '@' {
            let at_pos = i - 1;
            if at_pos == 0 || chars[at_pos - 1].is_whitespace() {
                let query: String = chars[i..end].iter().collect();
                return Some((at_pos, query));
            }
            return None;
        }
        i -= 1;
    }
    None
}

/// Replace `@<query>` before `cursor_char_idx` with `@<email> `, returning `(new_line, new_cursor_char_idx)`.
pub fn apply_at_mention_completion(
    line: &str,
    cursor_char_idx: usize,
    email: &str,
) -> Option<(String, usize)> {
    let (at_pos, _) = extract_at_mention_token(line, cursor_char_idx)?;
    let chars: Vec<char> = line.chars().collect();
    let end = cursor_char_idx.min(chars.len());
    let prefix: String = chars[..at_pos].iter().collect();
    let suffix: String = chars[end..].iter().collect();
    let insertion = format!("@{email} ");
    let new_cursor = at_pos + insertion.chars().count();
    Some((format!("{prefix}{insertion}{suffix}"), new_cursor))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Attendee, RsvpStatus};

    fn make_ev(id: &str, attendees: Vec<(&str, Option<&str>)>) -> CalendarEvent {
        CalendarEvent {
            id: id.to_string(),
            ical_uid: None,
            summary: id.to_string(),
            description: None,
            location: None,
            start_rfc3339: None,
            end_rfc3339: None,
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
            organizer_email: None,
            attendees: attendees
                .into_iter()
                .map(|(email, name)| Attendee {
                    email: email.to_string(),
                    display_name: name.map(ToString::to_string),
                    response_status: RsvpStatus::Accepted,
                    is_self: false,
                    is_organizer: false,
                    optional: false,
                    comment: None,
                })
                .collect(),
            conference_rooms: Vec::new(),
            conference_room_emails: Vec::new(),
            attachments: Vec::new(),
            html_links: Vec::new(),
            color_id: None,
            visibility: None,
            guests_can_modify: false,
            transparency: None,
        }
    }

    #[test]
    fn contact_directory_ranks_and_filters_resource_emails() {
        let mut dir = ContactDirectory::default();
        dir.set_remote_contacts(vec![
            Contact {
                name: Some("Other Person".to_string()),
                email: "other@example.com".to_string(),
                frequency: 0,
                tier: ContactRankTier::OtherContacts,
            },
            Contact {
                name: Some("Google Contact".to_string()),
                email: "gcontact@example.com".to_string(),
                frequency: 0,
                tier: ContactRankTier::GoogleContacts,
            },
        ]);

        let e1 = make_ev(
            "e1",
            vec![
                ("freq@example.com", Some("Frequent")),
                ("room@resource.calendar.google.com", Some("Room 1")),
            ],
        );
        let e2 = make_ev("e2", vec![("freq@example.com", None)]);
        let cur = make_ev("cur", vec![("current@example.com", Some("Current Guest"))]);

        let ranked = dir.ranked_contacts(&[e1, e2], Some(&cur));
        let emails: Vec<&str> = ranked.iter().map(|c| c.email.as_str()).collect();
        assert_eq!(
            emails,
            vec![
                "current@example.com",
                "freq@example.com",
                "gcontact@example.com",
                "other@example.com"
            ]
        );
    }

    #[test]
    fn attendee_and_at_mention_token_extraction_and_completion() {
        assert_eq!(extract_attendee_token("a@b.com, ali"), " ali");
        assert_eq!(
            apply_attendee_completion("a@b.com, ali", "alice@example.com"),
            "a@b.com, alice@example.com, "
        );

        let (pos, q) = extract_at_mention_token("Ping @ali about doc", 9).unwrap();
        assert_eq!(pos, 5);
        assert_eq!(q, "ali");
        let (done, new_c) =
            apply_at_mention_completion("Ping @ali about doc", 9, "alice@example.com").unwrap();
        assert_eq!(done, "Ping @alice@example.com  about doc");
        assert_eq!(new_c, 24);

        // Email address in middle of word should NOT trigger @-mention
        assert!(extract_at_mention_token("mail foo@bar", 12).is_none());
    }
}
