use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use url::Url;

use crate::auth::{TokenManager, SCOPE_CONTACTS_OTHER_READONLY, SCOPE_CONTACTS_READONLY};
use crate::gmail::Thread;

const PEOPLE_CONNECTIONS_URL: &str = "https://people.googleapis.com/v1/people/me/connections";
const PEOPLE_OTHER_CONTACTS_URL: &str = "https://people.googleapis.com/v1/otherContacts";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContactSource {
    Local,
    GoogleContacts,
    OtherContacts,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Contact {
    pub name: Option<String>,
    pub email: String,
    #[serde(default)]
    pub frequency: u32,
    #[serde(default = "default_local_source")]
    pub source: ContactSource,
}

fn default_local_source() -> ContactSource {
    ContactSource::Local
}

impl Contact {
    pub fn display_formatted(&self) -> String {
        match &self.name {
            Some(name) if !name.trim().is_empty() => format!("{name} <{}>", self.email),
            _ => self.email.clone(),
        }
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

/// Optional Google People API v1 adapter (`connections` + `otherContacts`).
#[derive(Debug, Clone)]
pub struct PeopleClient {
    http: reqwest::Client,
    tokens: TokenManager,
    enabled: bool,
}

impl PeopleClient {
    pub fn new(tokens: TokenManager, enabled: bool) -> Self {
        Self {
            http: reqwest::Client::new(),
            tokens,
            enabled,
        }
    }

    pub async fn is_available(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.tokens.has_scope(SCOPE_CONTACTS_READONLY).await
            || self.tokens.has_scope(SCOPE_CONTACTS_OTHER_READONLY).await
    }

    /// Fetch contacts from Google People API (`connections` + `otherContacts`).
    /// Degrades cleanly to an empty list when disabled or scope not granted.
    pub async fn fetch_contacts(&self) -> Result<Vec<Contact>> {
        if !self.enabled {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();
        if self.tokens.has_scope(SCOPE_CONTACTS_READONLY).await {
            let conns = self.fetch_connections().await?;
            results.extend(conns);
        }
        if self.tokens.has_scope(SCOPE_CONTACTS_OTHER_READONLY).await {
            let others = self.fetch_other_contacts().await?;
            results.extend(others);
        }
        Ok(results)
    }

    async fn fetch_connections(&self) -> Result<Vec<Contact>> {
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..10 {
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
                .bearer_auth(token)
                .send()
                .await
                .context("People API connections request failed")?;
            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                bail!("People API connections error ({status}): {text}");
            }

            let parsed: ConnectionsResponse = resp.json().await?;
            for person in parsed.connections {
                push_person_contacts(person, ContactSource::GoogleContacts, &mut out);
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

        for _ in 0..10 {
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
                .bearer_auth(token)
                .send()
                .await
                .context("People API otherContacts request failed")?;
            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                bail!("People API otherContacts error ({status}): {text}");
            }

            let parsed: OtherContactsResponse = resp.json().await?;
            for person in parsed.other_contacts {
                push_person_contacts(person, ContactSource::OtherContacts, &mut out);
            }
            page_token = parsed.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(out)
    }
}

fn push_person_contacts(person: PersonEntry, source: ContactSource, out: &mut Vec<Contact>) {
    let display_name = person
        .names
        .into_iter()
        .find_map(|n| n.display_name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    for email in person.email_addresses {
        if let Some(addr) = email.value.map(|s| s.trim().to_string()) {
            if !addr.is_empty() && addr.contains('@') {
                out.push(Contact {
                    name: display_name.clone(),
                    email: addr,
                    frequency: 1,
                    source,
                });
            }
        }
    }
}

/// Offline-capable contact directory merging synced thread addresses with Google Contacts.
#[derive(Debug, Clone, Default)]
pub struct ContactDirectory {
    by_email: HashMap<String, Contact>,
}

impl ContactDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_contacts(contacts: Vec<Contact>) -> Self {
        let mut dir = Self::new();
        dir.merge(contacts);
        dir
    }

    pub fn merge(&mut self, contacts: impl IntoIterator<Item = Contact>) {
        for c in contacts {
            let key = c.email.trim().to_ascii_lowercase();
            if key.is_empty() || !key.contains('@') {
                continue;
            }
            match self.by_email.get_mut(&key) {
                Some(existing) => {
                    existing.frequency = existing.frequency.saturating_add(c.frequency.max(1));
                    if existing.name.is_none() && c.name.is_some() {
                        existing.name = c.name;
                    } else if c.source == ContactSource::GoogleContacts && c.name.is_some() {
                        existing.name = c.name;
                        existing.source = ContactSource::GoogleContacts;
                    }
                }
                None => {
                    self.by_email.insert(
                        key,
                        Contact {
                            name: c.name,
                            email: c.email.trim().to_string(),
                            frequency: c.frequency.max(1),
                            source: c.source,
                        },
                    );
                }
            }
        }
    }

    /// Extract sender/recipient contacts from synced Gmail threads and merge them locally.
    pub fn ingest_threads(&mut self, threads: &[Thread]) {
        for thread in threads {
            for msg in &thread.messages {
                for header_name in ["From", "To", "Cc"] {
                    if let Some(val) = msg.header(header_name) {
                        for (name, email) in parse_email_addresses(val) {
                            self.merge(std::iter::once(Contact {
                                name,
                                email,
                                frequency: 1,
                                source: ContactSource::Local,
                            }));
                        }
                    }
                }
            }
        }
    }

    pub fn all_contacts(&self) -> Vec<Contact> {
        let mut list: Vec<Contact> = self.by_email.values().cloned().collect();
        list.sort_by(|a, b| {
            b.frequency
                .cmp(&a.frequency)
                .then_with(|| a.email.cmp(&b.email))
        });
        list
    }

    /// Search contacts by prefix/substring match against email or display name.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&Contact> {
        let q = query.trim().to_ascii_lowercase();
        let mut matches: Vec<(&Contact, u8)> = self
            .by_email
            .values()
            .filter_map(|c| {
                if q.is_empty() {
                    return Some((c, 2));
                }
                let email_lc = c.email.to_ascii_lowercase();
                let name_lc = c
                    .name
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();

                if email_lc.starts_with(&q) || name_lc.starts_with(&q) {
                    Some((c, 0))
                } else if email_lc.contains(&q) || name_lc.contains(&q) {
                    Some((c, 1))
                } else {
                    None
                }
            })
            .collect();

        matches.sort_by(|(a, rank_a), (b, rank_b)| {
            rank_a
                .cmp(rank_b)
                .then_with(|| b.frequency.cmp(&a.frequency))
                .then_with(|| a.email.cmp(&b.email))
        });

        matches.into_iter().take(limit).map(|(c, _)| c).collect()
    }
}

/// Parse an RFC 5322 address list header such as `"Ada Lovelace <ada@example.org>, bob@example.com"`.
pub fn parse_email_addresses(header: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in header.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' if !in_quotes => {
                if let Some(parsed) = parse_single_address(&current) {
                    out.push(parsed);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if let Some(parsed) = parse_single_address(&current) {
        out.push(parsed);
    }
    out
}

fn parse_single_address(raw: &str) -> Option<(Option<String>, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if lt < gt {
            let email = trimmed[lt + 1..gt].trim().to_string();
            if !email.contains('@') {
                return None;
            }
            let name_raw = trimmed[..lt].trim().trim_matches('"').trim();
            let name = if name_raw.is_empty() {
                None
            } else {
                Some(name_raw.to_string())
            };
            return Some((name, email));
        }
    }
    if trimmed.contains('@') && !trimmed.contains(char::is_whitespace) {
        return Some((None, trimmed.to_string()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_addresses_with_quoted_commas() {
        let header = r#""Lovelace, Ada" <ada@example.org>, grace@example.com, Alan Turing <alan@example.net>"#;
        let parsed = parse_email_addresses(header);
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed[0],
            (
                Some("Lovelace, Ada".to_string()),
                "ada@example.org".to_string()
            )
        );
        assert_eq!(parsed[1], (None, "grace@example.com".to_string()));
        assert_eq!(
            parsed[2],
            (
                Some("Alan Turing".to_string()),
                "alan@example.net".to_string()
            )
        );
    }

    #[test]
    fn contact_directory_merges_and_ranks_search() {
        let mut dir = ContactDirectory::new();
        dir.merge([
            Contact {
                name: None,
                email: "alice@example.com".to_string(),
                frequency: 3,
                source: ContactSource::Local,
            },
            Contact {
                name: Some("Alice Example".to_string()),
                email: "ALICE@example.com".to_string(),
                frequency: 1,
                source: ContactSource::GoogleContacts,
            },
            Contact {
                name: Some("Bob".to_string()),
                email: "bob@example.com".to_string(),
                frequency: 10,
                source: ContactSource::Local,
            },
        ]);

        let res = dir.search("ali", 5);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name.as_deref(), Some("Alice Example"));
        assert_eq!(res[0].frequency, 4);
    }
}
