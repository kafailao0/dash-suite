use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::auth::{TokenManager, SCOPE_CALENDAR_EVENTS};

const CALENDAR_BASE_URL: &str = "https://www.googleapis.com/calendar/v3/calendars/primary/events";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsvpStatus {
    Accepted,
    Tentative,
    Declined,
}

impl RsvpStatus {
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Tentative => "tentative",
            Self::Declined => "declined",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEvent {
    pub id: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(rename = "iCalUID", default)]
    pub ical_uid: Option<String>,
    #[serde(default)]
    pub html_link: Option<String>,
    #[serde(default)]
    pub attendees: Vec<CalendarAttendee>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarAttendee {
    pub email: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub response_status: Option<String>,
    #[serde(rename = "self", default)]
    pub is_self: bool,
}

#[derive(Debug, Deserialize)]
struct EventListResponse {
    #[serde(default)]
    items: Vec<CalendarEvent>,
}

#[derive(Debug, Clone)]
pub enum CalendarRsvpResult {
    Disabled,
    EventNotFound,
    Updated(CalendarEvent),
}

/// Optional Google Calendar API v3 adapter for RSVP updates by `iCalUID`.
#[derive(Debug, Clone)]
pub struct CalendarClient {
    http: reqwest::Client,
    tokens: TokenManager,
    enabled: bool,
}

impl CalendarClient {
    pub fn new(tokens: TokenManager, enabled: bool) -> Self {
        Self {
            http: reqwest::Client::new(),
            tokens,
            enabled,
        }
    }

    /// Returns true if Calendar is enabled in config AND the OAuth token has `calendar.events`.
    pub async fn is_available(&self) -> bool {
        self.enabled && self.tokens.has_scope(SCOPE_CALENDAR_EVENTS).await
    }

    pub async fn find_event_by_ical_uid(&self, ical_uid: &str) -> Result<Option<CalendarEvent>> {
        if !self.is_available().await {
            return Ok(None);
        }
        let mut url = Url::parse(CALENDAR_BASE_URL)?;
        url.query_pairs_mut().append_pair("iCalUID", ical_uid);

        let token = self.tokens.access_token().await?;
        let resp = self
            .http
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .context("Google Calendar lookup failed")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("Calendar API error ({status}): {text}");
        }

        let list: EventListResponse = resp
            .json()
            .await
            .context("failed to decode Calendar event list")?;
        Ok(list.items.into_iter().next())
    }

    /// Lookup event by `iCalUID` and PATCH self attendee's `responseStatus`.
    /// Degrades cleanly to `CalendarRsvpResult::Disabled` when scope/feature is not enabled.
    pub async fn respond_to_invite(
        &self,
        ical_uid: &str,
        status: RsvpStatus,
    ) -> Result<CalendarRsvpResult> {
        if !self.is_available().await {
            return Ok(CalendarRsvpResult::Disabled);
        }

        let Some(mut event) = self.find_event_by_ical_uid(ical_uid).await? else {
            return Ok(CalendarRsvpResult::EventNotFound);
        };

        let mut updated_any = false;
        for attendee in &mut event.attendees {
            if attendee.is_self {
                attendee.response_status = Some(status.as_api_str().to_string());
                updated_any = true;
            }
        }
        if !updated_any {
            return Ok(CalendarRsvpResult::EventNotFound);
        }

        let url = Url::parse(&format!("{CALENDAR_BASE_URL}/{}", event.id))?;
        let token = self.tokens.access_token().await?;
        let payload = json!({
            "attendees": event.attendees,
        });

        let resp = self
            .http
            .patch(url)
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .context("Google Calendar PATCH RSVP failed")?;

        if !resp.status().is_success() {
            let code = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("Calendar RSVP update failed ({code}): {text}");
        }

        let updated: CalendarEvent = resp
            .json()
            .await
            .context("failed to decode updated Calendar event")?;
        Ok(CalendarRsvpResult::Updated(updated))
    }
}
