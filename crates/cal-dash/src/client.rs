//! Google Calendar REST API v3 async client built on `dash_auth::TokenManager`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, NaiveTime, TimeZone, Utc};
use dash_auth::{TokenManager, SCOPE_CALENDAR};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

use crate::models::{
    active_tz, local_datetime_to_rfc3339, CalendarEvent, EventFormDraft, OooDeclineMode, RsvpScope,
    RsvpStatus, WorkLocationType, WorkingHoursSchedule, YearDaySummary,
};
use crate::move_slots::{merge_busy_intervals, BusyInterval, FreeBusyWeekData};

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

    /// Execute an HTTP request with automatic 401 token refresh and 429/5xx exponential backoff.
    async fn send_json_request(
        &self,
        method: Method,
        url: &Url,
        body: Option<&Value>,
        op: &str,
    ) -> Result<Value> {
        let mut backoff_ms = 300u64;
        let mut refreshed = false;

        for attempt in 0..=3 {
            let token = self.tokens.access_token().await?;
            let mut req = self
                .http
                .request(method.clone(), url.clone())
                .bearer_auth(&token);
            if let Some(payload) = body {
                req = req.json(payload);
            }
            let resp = req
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
                let text = resp.text().await.unwrap_or_default();
                return Err(format_google_api_error(op, status, &text));
            }
            if status == StatusCode::NO_CONTENT {
                return Ok(Value::Null);
            }
            let text = resp.text().await.unwrap_or_default();
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            let val: Value = serde_json::from_str(&text)
                .with_context(|| format!("{op}: failed to decode JSON response"))?;
            return Ok(val);
        }

        bail!("{op}: exceeded retry limit")
    }

    async fn get_json(&self, url: &Url, op: &str) -> Result<Value> {
        self.send_json_request(Method::GET, url, None, op).await
    }

    async fn post_json(&self, url: &Url, body: &Value, op: &str) -> Result<Value> {
        self.send_json_request(Method::POST, url, Some(body), op)
            .await
    }

    async fn patch_json(&self, url: &Url, body: &Value, op: &str) -> Result<Value> {
        self.send_json_request(Method::PATCH, url, Some(body), op)
            .await
    }

    async fn delete_req(&self, url: &Url, op: &str) -> Result<()> {
        let _ = self
            .send_json_request(Method::DELETE, url, None, op)
            .await?;
        Ok(())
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

    fn event_url(event_id: &str) -> Result<Url> {
        let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events/"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("cannot modify calendar URL path"))?
            .pop_if_empty()
            .push(event_id);
        Ok(url)
    }

    async fn fetch_instances_paginated(
        &self,
        master_id: &str,
        time_min: &str,
        time_max: &str,
    ) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..3 {
            let mut url = Self::event_url(master_id)?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("cannot modify instances URL path"))?
                .push("instances");
            {
                let mut qp = url.query_pairs_mut();
                qp.append_pair("timeMin", time_min)
                    .append_pair("timeMax", time_max)
                    .append_pair("maxResults", "250");
                if let Some(ref pt) = page_token {
                    qp.append_pair("pageToken", pt);
                }
            }
            let val = self.get_json(&url, "Calendar list instances").await?;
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
        Ok(items)
    }

    async fn patch_single_rsvp(
        &self,
        event_id: &str,
        prefetched: Option<&Value>,
        user_email: &str,
        status: RsvpStatus,
        note: Option<&str>,
    ) -> Result<()> {
        let url = Self::event_url(event_id)?;
        let current_json = match prefetched {
            Some(v) => v.clone(),
            None => self.get_json(&url, "Calendar RSVP fetch").await?,
        };
        let patch_body = build_rsvp_patch_body(&current_json, user_email, status, note);
        let mut patch_url = url;
        patch_url
            .query_pairs_mut()
            .append_pair("sendUpdates", "all");
        let _ = self
            .patch_json(&patch_url, &patch_body, "Calendar RSVP patch")
            .await?;
        Ok(())
    }

    async fn patch_targets_concurrently(
        &self,
        targets: Vec<InstancePatchTarget>,
        user_email: &str,
        status: RsvpStatus,
        note: Option<&str>,
    ) -> Result<()> {
        if targets.is_empty() {
            return Ok(());
        }
        let sem = Arc::new(Semaphore::new(4));
        let mut set = JoinSet::new();
        for target in targets {
            let client = self.clone();
            let permit_sem = Arc::clone(&sem);
            let email = user_email.to_string();
            let note_owned = note.map(ToString::to_string);
            set.spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok();
                let res = client
                    .patch_single_rsvp(
                        &target.id,
                        target.prefetched_json.as_ref(),
                        &email,
                        status,
                        note_owned.as_deref(),
                    )
                    .await;
                (target.id, res)
            });
        }

        let mut failed_ids = Vec::new();
        while let Some(res) = set.join_next().await {
            if let Ok((id, Err(_))) = res {
                failed_ids.push(id);
            }
        }

        // Retry failures sequentially with a fresh GET
        for id in failed_ids {
            self.patch_single_rsvp(&id, None, user_email, status, note)
                .await?;
        }
        Ok(())
    }

    /// RSVP to a single instance, this-and-following, or all events in a recurring series.
    pub async fn rsvp_event(
        &self,
        ev: &CalendarEvent,
        status: RsvpStatus,
        scope: RsvpScope,
        note: Option<&str>,
        related_master_ids: &[String],
        user_email: &str,
    ) -> Result<()> {
        let ref_utc = ev
            .start_local()
            .map(|dt| dt.with_timezone(&Utc))
            .or_else(|| {
                ev.start_date.and_then(|d| {
                    d.and_hms_opt(0, 0, 0)
                        .map(|ndt| Utc.from_utc_datetime(&ndt))
                })
            })
            .unwrap_or_else(Utc::now);
        let now_utc = Utc::now();

        match scope {
            RsvpScope::ThisInstance => {
                self.patch_single_rsvp(&ev.id, None, user_email, status, note)
                    .await
            }
            RsvpScope::AllEvents => {
                let mut masters: Vec<String> = Vec::new();
                let mut seen = HashSet::new();
                if let Some(ref mid) = ev.recurring_event_id {
                    if seen.insert(mid.clone()) {
                        masters.push(mid.clone());
                    }
                }
                for mid in related_master_ids {
                    if seen.insert(mid.clone()) {
                        masters.push(mid.clone());
                    }
                }
                if masters.is_empty() {
                    return self
                        .patch_single_rsvp(&ev.id, None, user_email, status, note)
                        .await;
                }

                let time_min = (now_utc.min(ref_utc) - ChronoDuration::days(30)).to_rfc3339();
                let time_max = (ref_utc + ChronoDuration::days(180)).to_rfc3339();

                let mut all_instances = Vec::new();
                for mid in &masters {
                    let _ = self
                        .patch_single_rsvp(mid, None, user_email, status, note)
                        .await;
                    if let Ok(insts) = self
                        .fetch_instances_paginated(mid, &time_min, &time_max)
                        .await
                    {
                        all_instances.extend(insts);
                    }
                }

                let targets =
                    select_instances_to_patch(&all_instances, status, note, None, Some(&ev.id));
                self.patch_targets_concurrently(targets, user_email, status, note)
                    .await
            }
            RsvpScope::ThisAndFollowing => {
                let Some(ref master_id) = ev.recurring_event_id else {
                    return self
                        .patch_single_rsvp(&ev.id, None, user_email, status, note)
                        .await;
                };

                let event_start_ts = ref_utc.timestamp();
                let win_min = now_utc.min(ref_utc).to_rfc3339();
                let win_max = (ref_utc + ChronoDuration::days(180)).to_rfc3339();
                let mut instances = self
                    .fetch_instances_paginated(master_id, &win_min, &win_max)
                    .await?;

                let has_earlier_upcoming = instances.iter().any(|item| {
                    item.get("status").and_then(Value::as_str) != Some("cancelled")
                        && extract_item_start_ts(item).is_some_and(|ts| ts < event_start_ts)
                });

                if !has_earlier_upcoming {
                    let _ = self
                        .patch_single_rsvp(master_id, None, user_email, status, note)
                        .await;
                    let from_start = ref_utc.to_rfc3339();
                    if let Ok(refreshed) = self
                        .fetch_instances_paginated(master_id, &from_start, &win_max)
                        .await
                    {
                        instances = refreshed;
                    }
                }

                let targets = select_instances_to_patch(
                    &instances,
                    status,
                    note,
                    Some(event_start_ts),
                    Some(&ev.id),
                );
                self.patch_targets_concurrently(targets, user_email, status, note)
                    .await
            }
        }
    }

    /// Create or update a standard, recurring, or Out-of-Office event from [`EventFormDraft`].
    pub async fn save_event_draft(
        &self,
        draft: &EventFormDraft,
        user_email: Option<&str>,
        send_updates: &str,
    ) -> Result<CalendarEvent> {
        let tz = active_tz();
        let tz_name = tz.name().to_string();

        let is_all_day_non_ooo = !draft.is_ooo
            && draft.start_time_str.trim() == "00:00"
            && draft.end_time_str.trim() == "24:00";

        let target_id = if draft.edit_master_series {
            draft
                .recurring_master_id
                .clone()
                .or_else(|| draft.editing_event_id.clone())
        } else {
            draft.editing_event_id.clone()
        };

        // Compute start/end objects (preserving master's original start date when editing a timed master series)
        let (start_obj, end_obj) = if is_all_day_non_ooo {
            let sd = NaiveDate::parse_from_str(draft.date_str.trim(), "%Y-%m-%d")
                .with_context(|| format!("invalid date `{}`", draft.date_str))?;
            let ed_incl = NaiveDate::parse_from_str(draft.end_date_str.trim(), "%Y-%m-%d")
                .unwrap_or(sd)
                .max(sd);
            let ed_excl = ed_incl + ChronoDuration::days(1);
            (
                json!({ "date": sd.format("%Y-%m-%d").to_string() }),
                json!({ "date": ed_excl.format("%Y-%m-%d").to_string() }),
            )
        } else if draft.edit_master_series {
            let mut effective_draft = draft.clone();
            if let Some(ref master_id) = target_id {
                if let Ok(master_url) = Self::event_url(master_id) {
                    if let Ok(master_val) = self.get_json(&master_url, "Fetch master event").await {
                        if let Some(dt_str) = master_val
                            .get("start")
                            .and_then(|s| s.get("dateTime"))
                            .and_then(Value::as_str)
                        {
                            if let Ok(orig_dt) = DateTime::parse_from_rfc3339(dt_str) {
                                let orig_local_date = orig_dt.with_timezone(&tz).date_naive();
                                effective_draft.date_str =
                                    orig_local_date.format("%Y-%m-%d").to_string();
                                effective_draft.end_date_str = effective_draft.date_str.clone();
                            }
                        }
                    }
                }
            }
            let (s_rfc, e_rfc) = effective_draft.to_local_rfc3339_pair(tz)?;
            (
                json!({ "dateTime": s_rfc, "timeZone": tz_name }),
                json!({ "dateTime": e_rfc, "timeZone": tz_name }),
            )
        } else {
            let (s_rfc, e_rfc) = draft.to_local_rfc3339_pair(tz)?;
            (
                json!({ "dateTime": s_rfc, "timeZone": tz_name }),
                json!({ "dateTime": e_rfc, "timeZone": tz_name }),
            )
        };

        let mut body = serde_json::Map::new();
        let summary = if draft.title.trim().is_empty() {
            if draft.is_ooo {
                "Out of Office".to_string()
            } else {
                "(No title)".to_string()
            }
        } else {
            draft.title.trim().to_string()
        };
        body.insert("summary".to_string(), json!(summary));
        body.insert("start".to_string(), start_obj);
        body.insert("end".to_string(), end_obj);

        let result_val = if draft.is_ooo {
            let mode = if draft.ooo_auto_decline {
                draft.ooo_decline_mode
            } else {
                OooDeclineMode::DeclineNone
            };
            let mut ooo_props = serde_json::Map::new();
            ooo_props.insert("autoDeclineMode".to_string(), json!(mode.as_api()));
            let msg = draft.ooo_decline_message.trim();
            if mode != OooDeclineMode::DeclineNone && !msg.is_empty() {
                ooo_props.insert("declineMessage".to_string(), json!(msg));
            }
            body.insert(
                "outOfOfficeProperties".to_string(),
                Value::Object(ooo_props),
            );
            body.insert("transparency".to_string(), json!("opaque"));

            if let Some(ref id) = target_id {
                let mut url = Self::event_url(id)?;
                url.query_pairs_mut().append_pair("sendUpdates", "none");
                self.patch_json(&url, &Value::Object(body), "Update OOO event")
                    .await?
            } else {
                body.insert("eventType".to_string(), json!("outOfOffice"));
                body.insert("visibility".to_string(), json!("public"));
                let url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
                self.post_json(&url, &Value::Object(body), "Create OOO event")
                    .await?
            }
        } else {
            body.insert("description".to_string(), json!(draft.description.trim()));
            body.insert("location".to_string(), json!(draft.location.trim()));
            body.insert(
                "guestsCanModify".to_string(),
                json!(draft.guests_can_modify),
            );

            // Deduplicated comma-separated attendees without forcing any corporate domain
            let mut attendees_list: Vec<Value> = Vec::new();
            let mut seen_emails: HashSet<String> = HashSet::new();
            for raw in draft.attendees_str.split(',') {
                let email = raw.trim();
                if email.is_empty() {
                    continue;
                }
                let lower = email.to_ascii_lowercase();
                if seen_emails.insert(lower) {
                    attendees_list.push(json!({ "email": email }));
                }
            }
            if !attendees_list.is_empty() {
                if let Some(me) = user_email.map(str::trim).filter(|s| !s.is_empty()) {
                    if !seen_emails.contains(&me.to_ascii_lowercase()) {
                        attendees_list.push(json!({
                            "email": me,
                            "self": true,
                            "responseStatus": "accepted"
                        }));
                    }
                }
                body.insert("attendees".to_string(), Value::Array(attendees_list));
            } else if target_id.is_some() {
                body.insert("attendees".to_string(), Value::Array(Vec::new()));
            }

            if draft.edit_master_series || draft.recurring_master_id.is_none() {
                if let Some(rrule) = draft.effective_rrule() {
                    body.insert("recurrence".to_string(), json!([rrule]));
                } else if target_id.is_some() && draft.recurring_master_id.is_some() {
                    body.insert("recurrence".to_string(), Value::Null);
                }
            }

            if draft.attach_gvc && draft.existing_hangout_link.is_none() {
                let req_id = format!("cal-dash-{}", Utc::now().timestamp_millis());
                body.insert(
                    "conferenceData".to_string(),
                    json!({
                        "createRequest": {
                            "requestId": req_id,
                            "conferenceSolutionKey": { "type": "hangoutsMeet" }
                        }
                    }),
                );
            }

            if let Some(ref id) = target_id {
                let mut url = Self::event_url(id)?;
                url.query_pairs_mut()
                    .append_pair("conferenceDataVersion", "1")
                    .append_pair("sendUpdates", send_updates);
                self.patch_json(&url, &Value::Object(body), "Update calendar event")
                    .await?
            } else {
                let mut url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
                url.query_pairs_mut()
                    .append_pair("conferenceDataVersion", "1")
                    .append_pair("sendUpdates", send_updates);
                self.post_json(&url, &Value::Object(body), "Create calendar event")
                    .await?
            }
        };

        CalendarEvent::from_api_json(&result_val, &HashMap::new())
            .ok_or_else(|| anyhow!("Google Calendar returned an unparseable event"))
    }

    /// Delete an event (`DELETE /calendars/primary/events/{event_id}?sendUpdates=...`).
    pub async fn delete_event(&self, event_id: &str, send_updates: &str) -> Result<()> {
        let mut url = Self::event_url(event_id)?;
        url.query_pairs_mut()
            .append_pair("sendUpdates", send_updates);
        self.delete_req(&url, "Delete calendar event").await
    }

    /// Move an event to a new start/end timestamp (`PATCH` with `{ start, end }` only).
    pub async fn move_event(
        &self,
        event_id: &str,
        new_start_rfc: &str,
        new_end_rfc: &str,
        tz: &str,
        send_updates: &str,
    ) -> Result<CalendarEvent> {
        let mut url = Self::event_url(event_id)?;
        url.query_pairs_mut()
            .append_pair("sendUpdates", send_updates);
        let body = json!({
            "start": { "dateTime": new_start_rfc, "timeZone": tz },
            "end": { "dateTime": new_end_rfc, "timeZone": tz }
        });
        let val = self.patch_json(&url, &body, "Move calendar event").await?;
        CalendarEvent::from_api_json(&val, &HashMap::new())
            .ok_or_else(|| anyhow!("Google Calendar returned an unparseable moved event"))
    }

    /// Replace any existing working-location event(s) on `date` with `loc`.
    pub async fn set_working_location(
        &self,
        date: NaiveDate,
        loc: &WorkLocationType,
    ) -> Result<CalendarEvent> {
        let tz = active_tz();
        let time_min = local_datetime_to_rfc3339(date, NaiveTime::MIN, tz);
        let time_max =
            local_datetime_to_rfc3339(date + ChronoDuration::days(1), NaiveTime::MIN, tz);

        let mut list_url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
        list_url
            .query_pairs_mut()
            .append_pair("eventTypes", "workingLocation")
            .append_pair("singleEvents", "true")
            .append_pair("timeMin", &time_min)
            .append_pair("timeMax", &time_max);

        if let Ok(list_val) = self
            .get_json(&list_url, "List existing working locations")
            .await
        {
            if let Some(items) = list_val.get("items").and_then(Value::as_array) {
                for item in items {
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        let _ = self.delete_event(id, "none").await;
                    }
                }
            }
        }

        let wl_props = match loc {
            WorkLocationType::Home => json!({
                "type": "homeOffice",
                "homeOffice": {}
            }),
            WorkLocationType::Office(label) => {
                let mut office = serde_json::Map::new();
                if !label.trim().is_empty() {
                    office.insert("label".to_string(), json!(label.trim()));
                }
                json!({
                    "type": "officeLocation",
                    "officeLocation": Value::Object(office)
                })
            }
            WorkLocationType::Custom(label) => json!({
                "type": "customLocation",
                "customLocation": { "label": label.trim() }
            }),
        };

        let body = json!({
            "eventType": "workingLocation",
            "summary": loc.badge_text(),
            "transparency": "transparent",
            "visibility": "public",
            "start": { "date": date.format("%Y-%m-%d").to_string() },
            "end": { "date": (date + ChronoDuration::days(1)).format("%Y-%m-%d").to_string() },
            "workingLocationProperties": wl_props
        });

        let post_url = Url::parse(&format!("{CALENDAR_API_BASE}/calendars/primary/events"))?;
        let val = self
            .post_json(&post_url, &body, "Set working location")
            .await?;
        CalendarEvent::from_api_json(&val, &HashMap::new())
            .ok_or_else(|| anyhow!("Google Calendar returned an unparseable working location"))
    }

    /// Query `POST /freeBusy` in chunks of 50 emails across `[start_date, end_date]` inclusive.
    pub async fn fetch_freebusy(
        &self,
        emails: &[String],
        start_date: NaiveDate,
        end_date: NaiveDate,
    ) -> Result<FreeBusyWeekData> {
        if emails.is_empty() {
            return Ok(FreeBusyWeekData::default());
        }
        let tz = active_tz();
        let time_min = local_datetime_to_rfc3339(start_date, NaiveTime::MIN, tz);
        let time_max =
            local_datetime_to_rfc3339(end_date + ChronoDuration::days(1), NaiveTime::MIN, tz);
        let url = Url::parse(&format!("{CALENDAR_API_BASE}/freeBusy"))?;

        let mut all_busy = Vec::new();
        let mut unavailable_count = 0usize;
        let mut checked_attendees = 0usize;

        for chunk in emails.chunks(50) {
            let items: Vec<Value> = chunk.iter().map(|e| json!({ "id": e })).collect();
            let body = json!({
                "timeMin": time_min,
                "timeMax": time_max,
                "timeZone": tz.name(),
                "items": items
            });
            let val = self.post_json(&url, &body, "Calendar freeBusy").await?;
            checked_attendees += chunk.len();

            if let Some(cals) = val.get("calendars").and_then(Value::as_object) {
                for (_email, cal_obj) in cals {
                    let has_err = cal_obj
                        .get("errors")
                        .and_then(Value::as_array)
                        .is_some_and(|errs| !errs.is_empty());
                    if has_err {
                        unavailable_count += 1;
                    }
                    if let Some(busy_arr) = cal_obj.get("busy").and_then(Value::as_array) {
                        for b in busy_arr {
                            if let (Some(s_str), Some(e_str)) = (
                                b.get("start").and_then(Value::as_str),
                                b.get("end").and_then(Value::as_str),
                            ) {
                                if let (Ok(s), Ok(e)) = (
                                    DateTime::parse_from_rfc3339(s_str),
                                    DateTime::parse_from_rfc3339(e_str),
                                ) {
                                    let su = s.with_timezone(&Utc);
                                    let eu = e.with_timezone(&Utc);
                                    if eu > su {
                                        all_busy.push(BusyInterval { start: su, end: eu });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(FreeBusyWeekData {
            attendee_busy: merge_busy_intervals(all_busy),
            unavailable_count,
            checked_attendees,
        })
    }
}

/// Target instance selected for RSVP patching by [`select_instances_to_patch`].
#[derive(Debug, Clone)]
pub struct InstancePatchTarget {
    pub id: String,
    pub start_ts: i64,
    pub prefetched_json: Option<Value>,
}

/// Build the `{ "attendees": [...] }` PATCH payload updating self's `responseStatus` and optional `comment`.
pub fn build_rsvp_patch_body(
    ev_json: &Value,
    user_email: &str,
    status: RsvpStatus,
    note: Option<&str>,
) -> Value {
    let trimmed_note = note.map(str::trim).filter(|s| !s.is_empty());
    let user_lower = user_email.trim().to_ascii_lowercase();

    let mut attendees: Vec<Value> = ev_json
        .get("attendees")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut found_self = false;
    for att in &mut attendees {
        let is_self = att.get("self").and_then(Value::as_bool) == Some(true)
            || (!user_lower.is_empty()
                && att
                    .get("email")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.trim().to_ascii_lowercase() == user_lower));
        if is_self {
            if let Some(obj) = att.as_object_mut() {
                obj.insert("responseStatus".to_string(), json!(status.as_api()));
                if let Some(n) = trimmed_note {
                    obj.insert("comment".to_string(), json!(n));
                }
            }
            found_self = true;
            break;
        }
    }

    if !found_self {
        let mut entry = serde_json::Map::new();
        entry.insert("email".to_string(), json!(user_email.trim()));
        entry.insert("self".to_string(), json!(true));
        entry.insert("responseStatus".to_string(), json!(status.as_api()));
        if let Some(n) = trimmed_note {
            entry.insert("comment".to_string(), json!(n));
        }
        attendees.push(Value::Object(entry));
    }

    json!({ "attendees": attendees })
}

fn extract_item_start_ts(item: &Value) -> Option<i64> {
    let start = item.get("start")?;
    if let Some(dt_str) = start.get("dateTime").and_then(Value::as_str) {
        return DateTime::parse_from_rfc3339(dt_str)
            .ok()
            .map(|dt| dt.timestamp());
    }
    if let Some(d_str) = start.get("date").and_then(Value::as_str) {
        return NaiveDate::parse_from_str(d_str, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .map(|ndt| Utc.from_utc_datetime(&ndt).timestamp());
    }
    None
}

/// Filter, sort chronologically, deduplicate, skip already-matching instances, cap at 52,
/// and reuse prefetched JSON when `attendees` is present and `attendeesOmitted != true`.
pub fn select_instances_to_patch(
    instances: &[Value],
    status: RsvpStatus,
    note: Option<&str>,
    min_start_ts: Option<i64>,
    force_id: Option<&str>,
) -> Vec<InstancePatchTarget> {
    let trimmed_note = note.map(str::trim).filter(|s| !s.is_empty());
    let mut candidates: Vec<(i64, String, &Value)> = Vec::new();

    for item in instances {
        if item.get("status").and_then(Value::as_str) == Some("cancelled") {
            continue;
        }
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let start_ts = extract_item_start_ts(item).unwrap_or(0);
        let is_forced = force_id == Some(id);
        if let Some(min_ts) = min_start_ts {
            if start_ts < min_ts && !is_forced {
                continue;
            }
        }
        candidates.push((start_ts, id.to_string(), item));
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<InstancePatchTarget> = Vec::new();

    for (start_ts, id, item) in candidates {
        if !seen.insert(id.clone()) {
            continue;
        }
        let is_forced = force_id == Some(id.as_str());
        let attendees_omitted = item.get("attendeesOmitted").and_then(Value::as_bool) == Some(true);
        let attendees_arr = item.get("attendees").and_then(Value::as_array);

        if !is_forced {
            if let Some(arr) = attendees_arr {
                if !attendees_omitted {
                    if let Some(self_att) = arr
                        .iter()
                        .find(|a| a.get("self").and_then(Value::as_bool) == Some(true))
                    {
                        let cur_status = self_att
                            .get("responseStatus")
                            .and_then(Value::as_str)
                            .map(RsvpStatus::from_api);
                        let cur_comment = self_att
                            .get("comment")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let status_matches = cur_status == Some(status);
                        let note_matches = match trimmed_note {
                            Some(n) => cur_comment == Some(n),
                            None => true,
                        };
                        if status_matches && note_matches {
                            continue;
                        }
                    }
                }
            }
        }

        let prefetched_json = if attendees_arr.is_some() && !attendees_omitted {
            Some(item.clone())
        } else {
            None
        };

        out.push(InstancePatchTarget {
            id,
            start_ts,
            prefetched_json,
        });
        if out.len() >= 52 {
            break;
        }
    }

    out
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

    #[test]
    fn build_rsvp_patch_body_updates_or_appends_self_with_note() {
        let ev_with_self = json!({
            "id": "e1",
            "attendees": [
                { "email": "boss@example.com", "responseStatus": "accepted" },
                { "email": "me@example.com", "self": true, "responseStatus": "needsAction" }
            ]
        });
        let patched = build_rsvp_patch_body(
            &ev_with_self,
            "me@example.com",
            RsvpStatus::Declined,
            Some("  Conflict with travel  "),
        );
        let atts = patched["attendees"].as_array().unwrap();
        assert_eq!(atts.len(), 2);
        assert_eq!(atts[1]["responseStatus"], "declined");
        assert_eq!(atts[1]["comment"], "Conflict with travel");

        let ev_without_self = json!({ "id": "e2", "attendees": [] });
        let appended = build_rsvp_patch_body(
            &ev_without_self,
            "me@example.com",
            RsvpStatus::Tentative,
            Some("   "),
        );
        let atts2 = appended["attendees"].as_array().unwrap();
        assert_eq!(atts2.len(), 1);
        assert_eq!(atts2[0]["email"], "me@example.com");
        assert_eq!(atts2[0]["self"], true);
        assert_eq!(atts2[0]["responseStatus"], "tentative");
        assert!(atts2[0].get("comment").is_none());
    }

    #[test]
    fn select_instances_to_patch_sorts_dedups_skips_matching_and_caps_52() {
        let mut items = vec![
            json!({
                "id": "cancelled_1",
                "status": "cancelled",
                "start": { "dateTime": "2026-07-01T10:00:00Z" }
            }),
            json!({
                "id": "already_yes",
                "status": "confirmed",
                "start": { "dateTime": "2026-07-02T10:00:00Z" },
                "attendees": [{ "email": "me@example.com", "self": true, "responseStatus": "accepted" }]
            }),
            json!({
                "id": "inst_late",
                "status": "confirmed",
                "start": { "dateTime": "2026-07-10T10:00:00Z" },
                "attendees": [{ "email": "me@example.com", "self": true, "responseStatus": "needsAction" }]
            }),
            json!({
                "id": "inst_early",
                "status": "confirmed",
                "start": { "dateTime": "2026-07-03T10:00:00Z" },
                "attendees": [{ "email": "me@example.com", "self": true, "responseStatus": "needsAction" }],
                "attendeesOmitted": true
            }),
            // Duplicate of inst_early
            json!({
                "id": "inst_early",
                "status": "confirmed",
                "start": { "dateTime": "2026-07-03T10:00:00Z" }
            }),
        ];

        let selected = select_instances_to_patch(&items, RsvpStatus::Accepted, None, None, None);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].id, "inst_early");
        assert!(selected[0].prefetched_json.is_none()); // attendeesOmitted == true
        assert_eq!(selected[1].id, "inst_late");
        assert!(selected[1].prefetched_json.is_some()); // attendees present & not omitted

        // Cap at 52
        items.clear();
        for i in 0..70 {
            items.push(json!({
                "id": format!("inst_{i:02}"),
                "status": "confirmed",
                "start": { "dateTime": format!("2026-08-{:02}T10:00:00Z", (i % 28) + 1) },
                "attendees": [{ "email": "me@example.com", "self": true, "responseStatus": "needsAction" }]
            }));
        }
        let capped = select_instances_to_patch(&items, RsvpStatus::Accepted, None, None, None);
        assert_eq!(capped.len(), 52);
    }
}
