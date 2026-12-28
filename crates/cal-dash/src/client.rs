//! Google Calendar REST API v3 async client built on `dash_auth::TokenManager`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, NaiveTime};
use dash_auth::{TokenManager, SCOPE_CALENDAR};
use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

use crate::models::{
    active_tz, local_datetime_to_rfc3339, CalendarEvent, RsvpStatus, WorkingHoursSchedule,
    YearDaySummary,
};

pub const CALENDAR_API_BASE: &str = "https://www.googleapis.com/calendar/v3";
pub const URL_ENABLE_CALENDAR_API: &str =
    "https://console.cloud.google.com/apis/library/calendar-json.googleapis.com";

const MAX_EVENT_PAGES: usize = 8;
const MAX_YEAR_PAGES: usize = 12;
const MAX_MASTER_FETCHES_PER_SYNC: usize = 4;
const MASTER_FETCH_CONCURRENCY: usize = 2;

/// Structured API error details (especially useful for detecting disabled Google Calendar API
/// or insufficient OAuth scopes and surfacing a clickable activation URL).
#[derive(Debug, Clone)]
pub struct ApiErrorInfo {
    pub title: String,
    pub message: String,
    pub activation_url: Option<String>,
    pub needs_reauth: bool,
}

/// Detect whether an error string indicates Google Calendar API is not enabled or OAuth
/// credentials/scopes are insufficient, returning actionable modal info.
pub fn classify_api_error(err_text: &str) -> Option<ApiErrorInfo> {
    let lower = err_text.to_ascii_lowercase();
    if lower.contains("accessnotconfigured")
        || lower.contains("has not been used in project")
        || lower.contains("is disabled")
        || lower.contains("calendar-json.googleapis.com")
    {
        let activation_url = extract_https_url(err_text)
            .filter(|u| {
                u.contains("console.cloud.google.com")
                    || u.contains("console.developers.google.com")
            })
            .or_else(|| Some(URL_ENABLE_CALENDAR_API.to_string()));
        return Some(ApiErrorInfo {
            title: "Google Calendar API Not Enabled".to_string(),
            message: err_text.to_string(),
            activation_url,
            needs_reauth: false,
        });
    }
    if lower.contains("insufficientpermissions")
        || lower.contains("insufficient authentication scopes")
        || lower.contains("invalid_grant")
        || lower.contains("run `--login`")
    {
        return Some(ApiErrorInfo {
            title: "Google Calendar Authorization Required".to_string(),
            message: err_text.to_string(),
            activation_url: None,
            needs_reauth: true,
        });
    }
    None
}

fn extract_https_url(text: &str) -> Option<String> {
    let idx = text.find("https://")?;
    let rest = &text[idx..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | ','))
        .unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches('.').to_string())
}

/// Result of fetching a date window of calendar events.
#[derive(Debug, Clone)]
pub struct FetchedEventsWindow {
    pub events: Vec<CalendarEvent>,
    pub master_recurrence_updates: HashMap<String, Vec<String>>,
    pub calendar_timezone: Option<String>,
}

/// Primary calendar profile metadata.
#[derive(Debug, Clone, Default)]
pub struct PrimaryCalendarMeta {
    pub email: Option<String>,
    pub timezone: Option<String>,
    pub working_hours: WorkingHoursSchedule,
}

#[derive(Debug, Clone)]
pub struct CalendarClient {
    http: reqwest::Client,
    tokens: Arc<TokenManager>,
}

impl CalendarClient {
    pub fn new(tokens: Arc<TokenManager>) -> Self {
        let http = reqwest::Client::builder()
            .gzip(true)
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http, tokens }
    }

    pub async fn has_calendar_scope(&self) -> bool {
        self.tokens.has_scope(SCOPE_CALENDAR).await
    }

    /// Execute a GET request with automatic 401 token refresh and 429/5xx exponential backoff.
    async fn get_json(&self, url: &Url, op: &str) -> Result<Value> {
        let mut backoff_ms = 300u64;
        let mut refreshed = false;

        for attempt in 0..=3 {
            let token = self.tokens.access_token().await?;
            let resp = self
                .http
                .get(url.clone())
                .bearer_auth(&token)
                .send()
                .await
                .with_context(|| format!("{op}: HTTP request failed"))?;

            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && !refreshed {
                refreshed = true;
                self.tokens.force_refresh().await?;
                continue;
            }
            if (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()) && attempt < 3
            {
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(4000);
                continue;
            }
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(format_google_api_error(op, status, &body));
            }
            let val: Value = resp
                .json()
                .await
                .with_context(|| format!("{op}: failed to decode JSON response"))?;
            return Ok(val);
        }

        bail!("{op}: exceeded retry limit")
    }

    /// Fetch expanded single events within `[start_date, end_date]` (inclusive), plus bounded
    /// master RRULE hydration (at most 4 missing master IDs per sync, concurrency 2).
    pub async fn fetch_events_window(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        existing_master_map: &HashMap<String, Vec<String>>,
    ) -> Result<FetchedEventsWindow> {
        let tz = active_tz();
        let time_min = local_datetime_to_rfc3339(start_date, NaiveTime::MIN, tz);
        let time_max =
            local_datetime_to_rfc3339(end_date + ChronoDuration::days(1), NaiveTime::MIN, tz);

        let mut raw_items: Vec<Value> = Vec::new();
        let mut calendar_timezone: Option<String> = None;
        let mut page_token: Option<String> = None;

        for _ in 0..MAX_EVENT_PAGES {
            let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs
                    .append_pair("singleEvents", "true")
                    .append_pair("orderBy", "startTime")
                    .append_pair("timeMin", &time_min)
                    .append_pair("timeMax", &time_max)
                    .append_pair("maxResults", "2500");
                if let Some(ref pt) = page_token {
                    pairs.append_pair("pageToken", pt);
                }
            }

            let val = self.get_json(&url, "Calendar list events").await?;
            if calendar_timezone.is_none() {
                calendar_timezone = val
                    .get("timeZone")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            }
            if let Some(items) = val.get("items").and_then(Value::as_array) {
                raw_items.extend(items.iter().cloned());
            }
            page_token = val
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            if page_token.is_none() {
                break;
            }
        }

        // Collect unique missing recurringEventIds (capped at MAX_MASTER_FETCHES_PER_SYNC).
        let mut missing_masters: Vec<String> = Vec::new();
        let mut seen_missing: HashSet<String> = HashSet::new();
        for item in &raw_items {
            if item.get("status").and_then(Value::as_str) == Some("cancelled") {
                continue;
            }
            if let Some(mid) = item.get("recurringEventId").and_then(Value::as_str) {
                if !existing_master_map.contains_key(mid) && seen_missing.insert(mid.to_string()) {
                    missing_masters.push(mid.to_string());
                    if missing_masters.len() >= MAX_MASTER_FETCHES_PER_SYNC {
                        break;
                    }
                }
            }
        }

        let mut master_updates: HashMap<String, Vec<String>> = HashMap::new();
        if !missing_masters.is_empty() {
            let sem = Arc::new(Semaphore::new(MASTER_FETCH_CONCURRENCY));
            let mut set = JoinSet::new();
            for master_id in missing_masters {
                let client = self.clone();
                let permit_sem = Arc::clone(&sem);
                set.spawn(async move {
                    let _permit = permit_sem.acquire_owned().await.ok();
                    let rules = client.fetch_master_recurrence(&master_id).await;
                    (master_id, rules)
                });
            }
            while let Some(res) = set.join_next().await {
                if let Ok((mid, Some(rules))) = res {
                    master_updates.insert(mid, rules);
                }
            }
        }

        // Combine existing + newly fetched master recurrence rules for parsing.
        let mut combined_masters = existing_master_map.clone();
        for (k, v) in &master_updates {
            combined_masters.insert(k.clone(), v.clone());
        }

        let mut events = Vec::with_capacity(raw_items.len());
        for item in &raw_items {
            if let Some(ev) = CalendarEvent::from_api_json(item, &combined_masters) {
                events.push(ev);
            }
        }

        Ok(FetchedEventsWindow {
            events,
            master_recurrence_updates: master_updates,
            calendar_timezone,
        })
    }

    /// Fetch a single master recurring event's `recurrence` array.
    /// Returns `Some(Vec::new())` when no recurrence field exists or on 404/410 so it is
    /// cached as empty and never re-queried; returns `None` on transient network errors.
    async fn fetch_master_recurrence(&self, master_id: &str) -> Option<Vec<String>> {
        let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events/")).ok()?;
        url.path_segments_mut().ok()?.pop_if_empty().push(master_id);
        url.query_pairs_mut().append_pair("fields", "id,recurrence");

        let token = self.tokens.access_token().await.ok()?;
        let resp = self.http.get(url).bearer_auth(&token).send().await.ok()?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
            return Some(Vec::new());
        }
        if !status.is_success() {
            return None;
        }
        let val: Value = resp.json().await.ok()?;
        let rules = val
            .get("recurrence")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Some(rules)
    }

    /// Lightweight paginated year summary fetch for Year heatmap view.
    pub async fn fetch_year_summary(&self, year: i32) -> Result<HashMap<String, YearDaySummary>> {
        let tz = active_tz();
        let start =
            NaiveDate::from_ymd_opt(year, 1, 1).ok_or_else(|| anyhow!("invalid year {year}"))?;
        let end = NaiveDate::from_ymd_opt(year + 1, 1, 1)
            .ok_or_else(|| anyhow!("invalid year {}", year + 1))?;
        let time_min = local_datetime_to_rfc3339(start, NaiveTime::MIN, tz);
        let time_max = local_datetime_to_rfc3339(end, NaiveTime::MIN, tz);

        let mut items = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..MAX_YEAR_PAGES {
            let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs
                    .append_pair("singleEvents", "true")
                    .append_pair("orderBy", "startTime")
                    .append_pair("timeMin", &time_min)
                    .append_pair("timeMax", &time_max)
                    .append_pair("maxResults", "2500")
                    .append_pair(
                        "fields",
                        "nextPageToken,items(id,start,end,eventType,status,attendees(self,responseStatus))",
                    );
                if let Some(ref pt) = page_token {
                    pairs.append_pair("pageToken", pt);
                }
            }

            let val = self.get_json(&url, "Calendar year summary").await?;
            if let Some(arr) = val.get("items").and_then(Value::as_array) {
                items.extend(arr.iter().cloned());
            }
            page_token = val
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            if page_token.is_none() {
                break;
            }
        }

        Ok(summarize_year_items(&items, year))
    }

    /// Fetch primary calendar metadata (`GET /calendars/primary`) including working hours.
    pub async fn fetch_working_hours(&self) -> Result<WorkingHoursSchedule> {
        let url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary"))?;
        let val = self.get_json(&url, "Calendar primary metadata").await?;
        Ok(WorkingHoursSchedule::from_calendar_json(&val))
    }

    /// Fetch primary calendar email, timezone, and working hours in a single call.
    pub async fn fetch_primary_meta(&self) -> Result<PrimaryCalendarMeta> {
        let url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary"))?;
        let val = self.get_json(&url, "Calendar primary metadata").await?;
        let email = val
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| s.contains('@'))
            .map(ToString::to_string);
        let timezone = val
            .get("timeZone")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let working_hours = WorkingHoursSchedule::from_calendar_json(&val);
        Ok(PrimaryCalendarMeta {
            email,
            timezone,
            working_hours,
        })
    }

    /// Fetch the primary calendar owner's email address (`GET /calendars/primary?fields=id`).
    pub async fn fetch_user_email(&self) -> Result<Option<String>> {
        let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary"))?;
        url.query_pairs_mut().append_pair("fields", "id");
        let val = self.get_json(&url, "Calendar user email").await?;
        Ok(val
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| s.contains('@'))
            .map(ToString::to_string))
    }

    /// Fetch a single event by Google Calendar event ID (`GET /calendars/primary/events/{eventId}`).
    pub async fn fetch_event_by_id(
        &self,
        event_id: &str,
        master_map: &HashMap<String, Vec<String>>,
    ) -> Result<Option<CalendarEvent>> {
        let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events/"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("cannot modify calendar URL path"))?
            .pop_if_empty()
            .push(event_id);
        let val = self.get_json(&url, "Calendar fetch event").await?;
        Ok(CalendarEvent::from_api_json(&val, master_map))
    }

    /// Find an event by iCalendar UID (`GET /calendars/primary/events?iCalUID=...&singleEvents=true`).
    pub async fn find_event_by_ical_uid(
        &self,
        ical_uid: &str,
        master_map: &HashMap<String, Vec<String>>,
    ) -> Result<Option<CalendarEvent>> {
        let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
        url.query_pairs_mut()
            .append_pair("iCalUID", ical_uid)
            .append_pair("singleEvents", "true");
        let val = self.get_json(&url, "Calendar find by iCalUID").await?;
        let Some(items) = val.get("items").and_then(Value::as_array) else {
            return Ok(None);
        };
        let events: Vec<CalendarEvent> = items
            .iter()
            .filter_map(|item| CalendarEvent::from_api_json(item, master_map))
            .collect();
        if events.is_empty() {
            return Ok(None);
        }
        // Prefer the next upcoming instance (or earliest today), otherwise the first match.
        let now = crate::models::now_local();
        let best = events
            .iter()
            .find(|ev| ev.end_local().is_some_and(|end| end >= now))
            .or_else(|| events.first())
            .cloned();
        Ok(best)
    }
}

/// Roll up lightweight year event items into per-date `YYYY-MM-DD -> YearDaySummary` entries.
pub fn summarize_year_items(items: &[Value], year: i32) -> HashMap<String, YearDaySummary> {
    let tz = active_tz();
    let mut map: HashMap<String, YearDaySummary> = HashMap::new();

    for item in items {
        if item.get("status").and_then(Value::as_str) == Some("cancelled") {
            continue;
        }
        let event_type = item
            .get("eventType")
            .and_then(Value::as_str)
            .unwrap_or("default");
        if event_type == "workingLocation" {
            continue;
        }

        let is_declined = item
            .get("attendees")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter().find_map(|a| {
                    if a.get("self").and_then(Value::as_bool) == Some(true) {
                        a.get("responseStatus")
                            .and_then(Value::as_str)
                            .map(RsvpStatus::from_api)
                    } else {
                        None
                    }
                })
            })
            == Some(RsvpStatus::Declined);

        let is_ooo = event_type == "outOfOffice";

        let start_obj = item.get("start");
        let end_obj = item.get("end");

        let (start_date, end_date_inclusive, is_all_day) = if let Some(s_str) = start_obj
            .and_then(|s| s.get("date"))
            .and_then(Value::as_str)
        {
            let Ok(sd) = NaiveDate::parse_from_str(s_str, "%Y-%m-%d") else {
                continue;
            };
            let ed_excl = end_obj
                .and_then(|e| e.get("date"))
                .and_then(Value::as_str)
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .unwrap_or_else(|| sd + ChronoDuration::days(1));
            let ed_incl = if ed_excl > sd {
                ed_excl - ChronoDuration::days(1)
            } else {
                sd
            };
            (sd, ed_incl, true)
        } else if let Some(dt_str) = start_obj
            .and_then(|s| s.get("dateTime"))
            .and_then(Value::as_str)
        {
            let Ok(start_dt) = DateTime::parse_from_rfc3339(dt_str) else {
                continue;
            };
            let start_local = start_dt.with_timezone(&tz);
            let sd = start_local.date_naive();
            let ed_incl = end_obj
                .and_then(|e| e.get("dateTime"))
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| {
                    let local = dt.with_timezone(&tz);
                    if local > start_local && local.time() == NaiveTime::MIN {
                        local.date_naive() - ChronoDuration::days(1)
                    } else {
                        local.date_naive()
                    }
                })
                .unwrap_or(sd)
                .max(sd);
            (sd, ed_incl, false)
        } else {
            continue;
        };

        let mut d = start_date.max(NaiveDate::from_ymd_opt(year, 1, 1).unwrap());
        let last = end_date_inclusive.min(NaiveDate::from_ymd_opt(year, 12, 31).unwrap());
        while d <= last {
            if d.year() == year {
                let key = d.format("%Y-%m-%d").to_string();
                let entry = map.entry(key).or_default();
                if is_declined {
                    entry.declined_count += 1;
                } else {
                    entry.event_count += 1;
                    if is_ooo {
                        entry.has_ooo = true;
                    }
                    if is_all_day {
                        entry.has_all_day = true;
                    }
                }
            }
            d += ChronoDuration::days(1);
        }
    }

    map
}

fn format_google_api_error(op: &str, status: StatusCode, body: &str) -> anyhow::Error {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("API error");
            let reason = err
                .get("errors")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|e| e.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let clean = msg.split_whitespace().collect::<Vec<_>>().join(" ");
            if !reason.is_empty() {
                return anyhow!("{op} failed ({status} {reason}): {clean}");
            }
            return anyhow!("{op} failed ({status}): {clean}");
        }
    }
    let brief = body
        .split_whitespace()
        .take(30)
        .collect::<Vec<_>>()
        .join(" ");
    anyhow!("{op} failed ({status}): {brief}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::set_active_tz;
    use serde_json::json;

    #[test]
    fn summarize_year_items_counts_events_declined_ooo_and_all_day() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let items = vec![
            json!({
                "id": "1",
                "status": "confirmed",
                "eventType": "default",
                "start": { "dateTime": "2026-07-15T10:00:00-07:00" },
                "end": { "dateTime": "2026-07-15T11:00:00-07:00" }
            }),
            json!({
                "id": "2",
                "status": "confirmed",
                "eventType": "default",
                "start": { "dateTime": "2026-07-15T12:00:00-07:00" },
                "end": { "dateTime": "2026-07-15T13:00:00-07:00" },
                "attendees": [{ "self": true, "responseStatus": "declined" }]
            }),
            json!({
                "id": "3",
                "status": "confirmed",
                "eventType": "outOfOffice",
                "start": { "date": "2026-07-16" },
                "end": { "date": "2026-07-18" }
            }),
            json!({
                "id": "4",
                "status": "cancelled",
                "start": { "date": "2026-07-15" },
                "end": { "date": "2026-07-16" }
            }),
        ];

        let summary = summarize_year_items(&items, 2026);
        let july15 = summary.get("2026-07-15").unwrap();
        assert_eq!(july15.event_count, 1);
        assert_eq!(july15.declined_count, 1);
        assert!(!july15.has_ooo);

        let july16 = summary.get("2026-07-16").unwrap();
        assert_eq!(july16.event_count, 1);
        assert!(july16.has_ooo);
        assert!(july16.has_all_day);

        let july17 = summary.get("2026-07-17").unwrap();
        assert_eq!(july17.event_count, 1);
        assert!(july17.has_ooo);

        assert!(!summary.contains_key("2026-07-18"));
    }

    #[test]
    fn classify_api_error_detects_disabled_api_and_reauth() {
        let disabled = classify_api_error(
            "Calendar list events failed (403 accessNotConfigured): Google Calendar API has not been used in project 123 before or it is disabled. Enable it by visiting https://console.cloud.google.com/apis/api/calendar-json.googleapis.com/overview?project=123",
        )
        .expect("should classify disabled API");
        assert!(!disabled.needs_reauth);
        assert!(disabled
            .activation_url
            .as_deref()
            .unwrap()
            .contains("calendar-json.googleapis.com"));

        let scopes = classify_api_error(
            "Calendar list events failed (403 insufficientPermissions): Request had insufficient authentication scopes.",
        )
        .expect("should classify reauth");
        assert!(scopes.needs_reauth);
    }
}
