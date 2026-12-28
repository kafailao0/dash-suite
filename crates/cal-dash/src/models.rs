//! Core calendar domain models, timezone subsystem, date math, RRULE formatting,
//! conflict/countdown helpers, and atomic cache/state persistence.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

use anyhow::{Context, Result};
use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset,
    TimeZone, Timelike, Utc, Weekday,
};
use chrono_tz::{Tz, TZ_VARIANTS};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

// ---------------------------------------------------------------------------
// Timezone Subsystem
// ---------------------------------------------------------------------------

/// Curated timezone presets shown in the timezone picker.
pub const TIMEZONE_PRESETS: &[(&str, &str)] = &[
    ("America/Los_Angeles", "Pacific / Los Angeles"),
    ("Asia/Hong_Kong", "Hong Kong"),
    ("Asia/Tokyo", "Tokyo"),
    ("America/New_York", "Eastern / New York"),
    ("Europe/London", "London"),
    ("Europe/Zurich", "Zurich"),
    ("Etc/UTC", "UTC"),
];

static ACTIVE_TZ: OnceLock<RwLock<Tz>> = OnceLock::new();
static SECONDARY_TZ: OnceLock<RwLock<Option<Tz>>> = OnceLock::new();

fn active_tz_lock() -> &'static RwLock<Tz> {
    ACTIVE_TZ.get_or_init(|| RwLock::new(chrono_tz::America::Los_Angeles))
}

fn secondary_tz_lock() -> &'static RwLock<Option<Tz>> {
    SECONDARY_TZ.get_or_init(|| RwLock::new(None))
}

/// Return the active primary display timezone.
pub fn active_tz() -> Tz {
    *active_tz_lock()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Set the active primary display timezone.
pub fn set_active_tz(tz: Tz) {
    if let Ok(mut guard) = active_tz_lock().write() {
        *guard = tz;
    }
    // Automatically clear secondary TZ if it matches the new primary TZ.
    if let Some(sec) = secondary_tz() {
        if same_timezone(sec, tz) {
            set_secondary_tz(None);
        }
    }
}

/// Return the optional secondary reference timezone (for dual-TZ gutter & inspector).
pub fn secondary_tz() -> Option<Tz> {
    *secondary_tz_lock()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Set or clear the optional secondary reference timezone.
pub fn set_secondary_tz(tz: Option<Tz>) {
    let primary = active_tz();
    let effective = tz.filter(|t| !same_timezone(*t, primary));
    if let Ok(mut guard) = secondary_tz_lock().write() {
        *guard = effective;
    }
}

/// Current wall-clock time in [`active_tz`].
pub fn now_local() -> DateTime<Tz> {
    Utc::now().with_timezone(&active_tz())
}

/// Return `true` when `a` and `b` have identical UTC offsets across the 15th of all 12 months
/// of the current year as well as at `Utc::now()`.
pub fn same_timezone(a: Tz, b: Tz) -> bool {
    if a == b {
        return true;
    }
    let now = Utc::now();
    let off_a = now.with_timezone(&a).offset().fix().local_minus_utc();
    let off_b = now.with_timezone(&b).offset().fix().local_minus_utc();
    if off_a != off_b {
        return false;
    }
    let year = now.year();
    for month in 1..=12 {
        if let Some(naive) =
            NaiveDate::from_ymd_opt(year, month, 15).and_then(|d| d.and_hms_opt(12, 0, 0))
        {
            let utc = Utc.from_utc_datetime(&naive);
            let oa = utc.with_timezone(&a).offset().fix().local_minus_utc();
            let ob = utc.with_timezone(&b).offset().fix().local_minus_utc();
            if oa != ob {
                return false;
            }
        }
    }
    true
}

/// Parse a timezone string supporting `"TZ="` prefix, common abbreviations, exact IANA names,
/// and case-insensitive scan over [`TZ_VARIANTS`].
pub fn parse_tz(raw: &str) -> Option<Tz> {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("TZ=").or_else(|| s.strip_prefix("tz=")) {
        s = rest.trim();
    }
    s = s.trim_matches('"').trim_matches('\'').trim();
    if s.is_empty() {
        return None;
    }

    match s.to_ascii_uppercase().as_str() {
        "UTC" | "GMT" | "Z" => return Some(chrono_tz::Etc::UTC),
        "PT" | "PST" | "PDT" => return Some(chrono_tz::America::Los_Angeles),
        "ET" | "EST" | "EDT" => return Some(chrono_tz::America::New_York),
        "CT" | "CDT" => return Some(chrono_tz::America::Chicago),
        "MT" | "MST" | "MDT" => return Some(chrono_tz::America::Denver),
        "HKT" => return Some(chrono_tz::Asia::Hong_Kong),
        "CST" => return Some(chrono_tz::Asia::Shanghai),
        "JST" => return Some(chrono_tz::Asia::Tokyo),
        "SGT" => return Some(chrono_tz::Asia::Singapore),
        "BST" => return Some(chrono_tz::Europe::London),
        "CET" | "CEST" => return Some(chrono_tz::Europe::Zurich),
        _ => {}
    }

    if let Ok(tz) = s.parse::<Tz>() {
        return Some(tz);
    }

    // Case-insensitive exact match (allowing spaces for underscores).
    let normalized = s.replace(' ', "_").to_ascii_lowercase();
    for &variant in TZ_VARIANTS.iter() {
        let name = variant.name();
        if name.eq_ignore_ascii_case(&normalized) {
            return Some(variant);
        }
    }

    // Match city suffix (e.g. "los_angeles" or "hong kong")
    for &variant in TZ_VARIANTS.iter() {
        let name = variant.name();
        if let Some((_, city)) = name.rsplit_once('/') {
            if city.eq_ignore_ascii_case(&normalized) {
                return Some(variant);
            }
        }
    }

    None
}

/// Format a UTC offset in seconds as `UTC`, `UTC+8`, `UTC-7`, or `UTC+5:30`.
pub fn format_utc_offset(secs: i32) -> String {
    if secs == 0 {
        return "UTC".to_string();
    }
    let sign = if secs >= 0 { '+' } else { '-' };
    let abs = secs.unsigned_abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    if mins == 0 {
        format!("UTC{sign}{hours}")
    } else {
        format!("UTC{sign}{hours}:{mins:02}")
    }
}

/// Return a short display abbreviation for `tz` on `ref_date` (e.g. `PDT`, `HKT`, `JST`, `UTC`).
pub fn tz_short_abbrev(tz: Tz, ref_date: NaiveDate) -> String {
    let probe_naive = ref_date
        .and_hms_opt(12, 0, 0)
        .unwrap_or_else(|| Utc::now().naive_utc());
    let dt = match tz.from_local_datetime(&probe_naive) {
        LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d,
        LocalResult::None => Utc.from_utc_datetime(&probe_naive).with_timezone(&tz),
    };
    let z = dt.format("%Z").to_string();
    let looks_numeric = z.is_empty()
        || z.starts_with('+')
        || z.starts_with('-')
        || z.chars()
            .all(|c| c.is_ascii_digit() || c == '+' || c == '-');
    if !looks_numeric {
        return z;
    }
    match tz.name() {
        "Asia/Hong_Kong" => "HKT".to_string(),
        "Asia/Tokyo" => "JST".to_string(),
        "Asia/Singapore" => "SGT".to_string(),
        "Asia/Shanghai" => "CST".to_string(),
        "Etc/UTC" | "UTC" => "UTC".to_string(),
        _ => format_utc_offset(dt.offset().fix().local_minus_utc()),
    }
}

/// City-qualified badge for the active timezone (e.g. `Los_Angeles (PST, UTC-8)` or `UTC`).
pub fn active_tz_badge() -> String {
    let now = now_local();
    let tz = active_tz();
    let abbrev = tz_short_abbrev(tz, now.date_naive());
    let offset = format_utc_offset(now.offset().fix().local_minus_utc());
    let city = tz.name().rsplit('/').next().unwrap_or(tz.name());
    if tz == chrono_tz::Etc::UTC || city == "UTC" {
        return "UTC".to_string();
    }
    if abbrev == offset {
        format!("{city} ({offset})")
    } else {
        format!("{city} ({abbrev}, {offset})")
    }
}

/// Short badge for the secondary timezone, if configured (e.g. `HKT`).
pub fn secondary_tz_badge() -> Option<String> {
    let sec = secondary_tz()?;
    let now = Utc::now().with_timezone(&sec);
    Some(tz_short_abbrev(sec, now.date_naive()))
}

/// Live preview string for a candidate timezone (e.g. `14:35 PDT (UTC-7)`).
pub fn format_tz_live_preview(tz: Tz) -> String {
    let now = Utc::now().with_timezone(&tz);
    let abbrev = tz_short_abbrev(tz, now.date_naive());
    let offset = format_utc_offset(now.offset().fix().local_minus_utc());
    if abbrev == offset {
        format!("{} {offset}", now.format("%H:%M"))
    } else {
        format!("{} {abbrev} ({offset})", now.format("%H:%M"))
    }
}

/// Convert a local `(date, time)` in `tz` into an RFC 3339 timestamp safely across DST transitions.
///
/// - Ambiguous fold (fall-back): picks the earlier occurrence.
/// - Non-existent gap (spring-forward): advances +1 hour with safe fallback.
pub fn local_datetime_to_rfc3339(date: NaiveDate, time: NaiveTime, tz: Tz) -> String {
    let ndt = NaiveDateTime::new(date, time);
    match tz.from_local_datetime(&ndt) {
        LocalResult::Single(dt) => dt.to_rfc3339(),
        LocalResult::Ambiguous(earliest, _) => earliest.to_rfc3339(),
        LocalResult::None => {
            let shifted = ndt + Duration::hours(1);
            match tz.from_local_datetime(&shifted) {
                LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.to_rfc3339(),
                LocalResult::None => {
                    let shifted2 = ndt + Duration::hours(2);
                    match tz.from_local_datetime(&shifted2) {
                        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.to_rfc3339(),
                        LocalResult::None => Utc.from_utc_datetime(&ndt).to_rfc3339(),
                    }
                }
            }
        }
    }
}

/// Convert a grid time slot (`mins_from_midnight` on `ref_date` in `primary_tz`) to `target_tz`.
///
/// Returns `(hour, minute, day_delta)` where `day_delta` is `-1`, `0`, `+1`, etc.
pub fn convert_grid_slot_to_tz(
    ref_date: NaiveDate,
    primary_tz: Tz,
    mins_from_midnight: u32,
    target_tz: Tz,
) -> (u32, u32, i32) {
    let extra_days = i64::from(mins_from_midnight / 1440);
    let rem = mins_from_midnight % 1440;
    let h = rem / 60;
    let m = rem % 60;
    let base_date = ref_date + Duration::days(extra_days);
    let time = NaiveTime::from_hms_opt(h, m, 0).unwrap_or(NaiveTime::MIN);
    let ndt = NaiveDateTime::new(base_date, time);
    let primary_dt = match primary_tz.from_local_datetime(&ndt) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt,
        LocalResult::None => {
            let shifted = ndt + Duration::hours(1);
            match primary_tz.from_local_datetime(&shifted) {
                LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt,
                LocalResult::None => Utc.from_utc_datetime(&ndt).with_timezone(&primary_tz),
            }
        }
    };
    let target_dt = primary_dt.with_timezone(&target_tz);
    let day_delta = (target_dt.date_naive() - ref_date).num_days() as i32;
    (target_dt.hour(), target_dt.minute(), day_delta)
}

fn read_environment_d_timezone() -> Option<Tz> {
    let home = dirs::home_dir()?;
    let path = home
        .join(".config")
        .join("environment.d")
        .join("timezone.conf");
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(tz) = parse_tz(trimmed) {
            return Some(tz);
        }
    }
    None
}

fn read_etc_localtime_timezone() -> Option<Tz> {
    let target = fs::read_link("/etc/localtime").ok()?;
    let target_str = target.to_string_lossy();
    let idx = target_str.find("zoneinfo/")?;
    let candidate = &target_str[idx + "zoneinfo/".len()..];
    let tz = parse_tz(candidate)?;
    if same_timezone(tz, chrono_tz::Etc::UTC) {
        return None;
    }
    Some(tz)
}

/// Resolve and apply startup primary & secondary timezones following the priority chain:
/// `state.json` -> `cache.user_timezone` -> `$TZ` -> `~/.config/environment.d/timezone.conf`
/// -> `/etc/localtime` symlink (ignoring UTC) -> `cache.timezone` -> `America/Los_Angeles`.
pub fn resolve_and_apply_startup_timezones(
    state: &CalendarStateFile,
    cache: &CalendarCacheFile,
) -> (Tz, Option<Tz>) {
    let primary = state
        .timezone
        .as_deref()
        .and_then(parse_tz)
        .or_else(|| cache.user_timezone.as_deref().and_then(parse_tz))
        .or_else(|| env::var("TZ").ok().as_deref().and_then(parse_tz))
        .or_else(read_environment_d_timezone)
        .or_else(read_etc_localtime_timezone)
        .or_else(|| cache.timezone.as_deref().and_then(parse_tz))
        .unwrap_or(chrono_tz::America::Los_Angeles);

    set_active_tz(primary);

    let secondary = state
        .secondary_timezone
        .as_deref()
        .and_then(parse_tz)
        .filter(|sec| !same_timezone(*sec, primary));

    set_secondary_tz(secondary);
    (primary, secondary)
}

// ---------------------------------------------------------------------------
// Views & Date Math
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CalendarView {
    Day,
    #[default]
    Week,
    Month,
    Year,
    Schedule,
    FourDay,
}

impl CalendarView {
    pub const ALL: &[CalendarView] = &[
        CalendarView::Day,
        CalendarView::Week,
        CalendarView::Month,
        CalendarView::Year,
        CalendarView::Schedule,
        CalendarView::FourDay,
    ];

    pub fn key_char(self) -> char {
        match self {
            CalendarView::Day => 'd',
            CalendarView::Week => 'w',
            CalendarView::Month => 'm',
            CalendarView::Year => 'y',
            CalendarView::Schedule => 's',
            CalendarView::FourDay => 'f',
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CalendarView::Day => "Day",
            CalendarView::Week => "Week",
            CalendarView::Month => "Month",
            CalendarView::Year => "Year",
            CalendarView::Schedule => "Schedule",
            CalendarView::FourDay => "4 Days",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            CalendarView::Day => "Single-day detailed hourly schedule",
            CalendarView::Week => "5-day workweek or 7-day full week grid",
            CalendarView::Month => "Monthly calendar overview with day agenda",
            CalendarView::Year => "12-month heatmap overview with day agenda",
            CalendarView::Schedule => "Chronological agenda list of upcoming events",
            CalendarView::FourDay => "Compact 4-day rolling hourly schedule",
        }
    }

    pub fn from_key_char(c: char) -> Option<Self> {
        match c.to_ascii_lowercase() {
            'd' => Some(CalendarView::Day),
            'w' => Some(CalendarView::Week),
            'm' => Some(CalendarView::Month),
            'y' => Some(CalendarView::Year),
            's' => Some(CalendarView::Schedule),
            'f' => Some(CalendarView::FourDay),
            _ => None,
        }
    }

    pub fn from_config_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "day" | "d" => Some(CalendarView::Day),
            "week" | "w" => Some(CalendarView::Week),
            "month" | "m" => Some(CalendarView::Month),
            "year" | "y" => Some(CalendarView::Year),
            "schedule" | "agenda" | "s" => Some(CalendarView::Schedule),
            "four_day" | "4day" | "4days" | "fourday" | "f" => Some(CalendarView::FourDay),
            _ => None,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            CalendarView::Day => "day",
            CalendarView::Week => "week",
            CalendarView::Month => "month",
            CalendarView::Year => "year",
            CalendarView::Schedule => "schedule",
            CalendarView::FourDay => "four_day",
        }
    }

    pub fn is_time_grid(self) -> bool {
        matches!(
            self,
            CalendarView::Day | CalendarView::Week | CalendarView::FourDay
        )
    }

    pub fn uses_day_events_bottom_strip(self) -> bool {
        matches!(self, CalendarView::Month | CalendarView::Year)
    }
}

/// Per-day rollup used by the Year heatmap view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct YearDaySummary {
    pub event_count: usize,
    pub declined_count: usize,
    pub has_ooo: bool,
    pub has_all_day: bool,
}

/// Number of calendar days in `(year, month)`.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month start");
    let next = NaiveDate::from_ymd_opt(next_y, next_m, 1).expect("valid next month start");
    (next - first).num_days() as u32
}

pub fn first_day_of_month(year: i32, month: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, 1).expect("valid first day of month")
}

pub fn last_day_of_month(year: i32, month: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, days_in_month(year, month))
        .expect("valid last day of month")
}

/// Shift `date` by `delta_months`, clamping the day to the target month's length.
pub fn shift_month(date: NaiveDate, delta_months: i32) -> NaiveDate {
    let total_months = date.year() * 12 + (date.month() as i32 - 1) + delta_months;
    let target_year = total_months.div_euclid(12);
    let target_month = (total_months.rem_euclid(12) + 1) as u32;
    let max_d = days_in_month(target_year, target_month);
    let target_day = date.day().min(max_d);
    NaiveDate::from_ymd_opt(target_year, target_month, target_day).expect("valid shifted date")
}

/// Clamp weekend days to Friday (Saturday -> Friday, Sunday -> Monday if forward? Wait:
/// standard 5-day workweek clamp maps Saturday -> Friday and Sunday -> Friday so jumping
/// to a weekend lands on the workweek).
pub fn clamp_weekday_for_5day(date: NaiveDate) -> NaiveDate {
    match date.weekday() {
        Weekday::Sat => date - Duration::days(1),
        Weekday::Sun => date - Duration::days(2),
        _ => date,
    }
}

/// Return the first day of the week containing `date`:
/// - `seven_day_mode == true`: Sunday
/// - `seven_day_mode == false`: Monday
pub fn start_of_week(date: NaiveDate, seven_day_mode: bool) -> NaiveDate {
    if seven_day_mode {
        let offset = i64::from(date.weekday().num_days_from_sunday());
        date - Duration::days(offset)
    } else {
        let offset = i64::from(date.weekday().num_days_from_monday());
        date - Duration::days(offset)
    }
}

/// Build the rows of dates covering `(year, month)`.
///
/// Each row has 7 days (Sun..Sat when `seven_day_mode == true`, Mon..Sun when `false`).
pub fn month_grid_weeks(year: i32, month: u32, seven_day_mode: bool) -> Vec<Vec<NaiveDate>> {
    let first = first_day_of_month(year, month);
    let last = last_day_of_month(year, month);
    let mut cur = start_of_week(first, seven_day_mode);
    let mut weeks = Vec::new();
    while cur <= last {
        let row: Vec<NaiveDate> = (0..7).map(|i| cur + Duration::days(i)).collect();
        weeks.push(row);
        cur += Duration::days(7);
    }
    weeks
}

// ---------------------------------------------------------------------------
// Calendar Domain Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum RsvpStatus {
    Accepted,
    Tentative,
    Declined,
    #[default]
    NeedsAction,
}

impl RsvpStatus {
    pub fn from_api(s: &str) -> Self {
        match s {
            "accepted" => RsvpStatus::Accepted,
            "tentative" => RsvpStatus::Tentative,
            "declined" => RsvpStatus::Declined,
            _ => RsvpStatus::NeedsAction,
        }
    }

    pub fn as_api(self) -> &'static str {
        match self {
            RsvpStatus::Accepted => "accepted",
            RsvpStatus::Tentative => "tentative",
            RsvpStatus::Declined => "declined",
            RsvpStatus::NeedsAction => "needsAction",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RsvpStatus::Accepted => "Yes",
            RsvpStatus::Tentative => "Maybe",
            RsvpStatus::Declined => "No",
            RsvpStatus::NeedsAction => "Pending",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RsvpScope {
    ThisInstance,
    ThisAndFollowing,
    AllEvents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RecurrencePreset {
    #[default]
    None,
    Daily,
    EveryWeekday,
    Weekly,
    Biweekly,
    Monthly,
    Custom(String),
}

impl RecurrencePreset {
    pub fn to_rrule(&self) -> Option<String> {
        match self {
            RecurrencePreset::None => None,
            RecurrencePreset::Daily => Some("RRULE:FREQ=DAILY".to_string()),
            RecurrencePreset::EveryWeekday => {
                Some("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_string())
            }
            RecurrencePreset::Weekly => Some("RRULE:FREQ=WEEKLY".to_string()),
            RecurrencePreset::Biweekly => Some("RRULE:FREQ=WEEKLY;INTERVAL=2".to_string()),
            RecurrencePreset::Monthly => Some("RRULE:FREQ=MONTHLY".to_string()),
            RecurrencePreset::Custom(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.starts_with("RRULE:") {
                    Some(trimmed.to_string())
                } else {
                    Some(format!("RRULE:{trimmed}"))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum OooDeclineMode {
    #[default]
    DeclineNone,
    OnlyNew,
    NewAndExisting,
}

impl OooDeclineMode {
    pub fn from_api(s: &str) -> Self {
        match s {
            "declineOnlyNewConflictingInvitations" => OooDeclineMode::OnlyNew,
            "declineAllConflictingInvitations" => OooDeclineMode::NewAndExisting,
            _ => OooDeclineMode::DeclineNone,
        }
    }

    pub fn as_api(self) -> &'static str {
        match self {
            OooDeclineMode::DeclineNone => "declineNone",
            OooDeclineMode::OnlyNew => "declineOnlyNewConflictingInvitations",
            OooDeclineMode::NewAndExisting => "declineAllConflictingInvitations",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            OooDeclineMode::DeclineNone => "Don't decline",
            OooDeclineMode::OnlyNew => "Decline new",
            OooDeclineMode::NewAndExisting => "Decline new & existing",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkLocationType {
    Home,
    Office(String),
    Custom(String),
}

impl WorkLocationType {
    pub fn badge_text(&self) -> String {
        match self {
            WorkLocationType::Home => "🏠 Home".to_string(),
            WorkLocationType::Office(label) => {
                if label.trim().is_empty() {
                    "🏢 Office".to_string()
                } else {
                    format!("🏢 {}", label.trim())
                }
            }
            WorkLocationType::Custom(label) => {
                if label.trim().is_empty() {
                    "📍 Custom".to_string()
                } else {
                    format!("📍 {}", label.trim())
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub email: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub response_status: RsvpStatus,
    #[serde(default)]
    pub is_self: bool,
    #[serde(default)]
    pub is_organizer: bool,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub comment: Option<String>,
}

impl Attendee {
    pub fn short_name(&self) -> String {
        if let Some(name) = self.display_name.as_deref() {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.email
            .split('@')
            .next()
            .unwrap_or(&self.email)
            .to_string()
    }

    pub fn role_suffix(&self) -> &'static str {
        if self.is_organizer {
            " (org)"
        } else if self.optional {
            " (opt)"
        } else {
            ""
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarAttachment {
    pub title: String,
    pub file_url: String,
}

/// User's Google Calendar working-hours schedule indexed by `weekday.num_days_from_monday()`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingHoursSchedule {
    pub enabled: bool,
    pub by_weekday: [Vec<(u32, u32)>; 7],
}

impl WorkingHoursSchedule {
    /// Parse working hours from `GET /calendars/primary` or Calendar Settings JSON if present.
    pub fn from_calendar_json(val: &Value) -> Self {
        let mut sched = Self::default();
        let Some(wh) = val
            .get("workingHours")
            .or_else(|| val.get("workingHoursProperties"))
        else {
            return sched;
        };
        let enabled = wh.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let mut any = false;
        if let Some(entries) = wh.get("entries").and_then(Value::as_array) {
            for entry in entries {
                let day_idx = match entry
                    .get("dayOfWeek")
                    .or_else(|| entry.get("weekday"))
                    .and_then(Value::as_str)
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("monday" | "mon" | "mo") => 0,
                    Some("tuesday" | "tue" | "tu") => 1,
                    Some("wednesday" | "wed" | "we") => 2,
                    Some("thursday" | "thu" | "th") => 3,
                    Some("friday" | "fri" | "fr") => 4,
                    Some("saturday" | "sat" | "sa") => 5,
                    Some("sunday" | "sun" | "su") => 6,
                    _ => continue,
                };
                let start = entry
                    .get("startTime")
                    .and_then(Value::as_str)
                    .and_then(parse_hhmm_minutes);
                let end = entry
                    .get("endTime")
                    .and_then(Value::as_str)
                    .and_then(parse_hhmm_minutes);
                if let (Some(s), Some(e)) = (start, end) {
                    if e > s {
                        sched.by_weekday[day_idx].push((s, e));
                        any = true;
                    }
                }
            }
        }
        sched.enabled = enabled && any;
        sched
    }

    /// Return `(start_min, end_min)` windows for `weekday`.
    /// Defaults to Mon–Fri `09:00..18:00` (`540..1080`) when disabled.
    pub fn windows_for_weekday(&self, weekday: Weekday) -> Vec<(u32, u32)> {
        let idx = weekday.num_days_from_monday() as usize;
        if self.enabled {
            self.by_weekday[idx].clone()
        } else if idx < 5 {
            vec![(540, 1080)]
        } else {
            Vec::new()
        }
    }
}

fn parse_hhmm_minutes(s: &str) -> Option<u32> {
    let mut parts = s.trim().split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    if h <= 24 && m < 60 {
        Some((h * 60 + m).min(1440))
    } else {
        None
    }
}

/// Core Google Calendar event model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub id: String,
    #[serde(default)]
    pub ical_uid: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub start_rfc3339: Option<String>,
    #[serde(default)]
    pub end_rfc3339: Option<String>,
    #[serde(default)]
    pub start_date: Option<NaiveDate>,
    #[serde(default)]
    pub end_date: Option<NaiveDate>,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub event_type: String,
    #[serde(default)]
    pub work_location: Option<WorkLocationType>,
    #[serde(default)]
    pub ooo_decline_mode: Option<OooDeclineMode>,
    #[serde(default)]
    pub ooo_decline_message: Option<String>,
    #[serde(default)]
    pub recurring_event_id: Option<String>,
    #[serde(default)]
    pub recurrence_rules: Vec<String>,
    #[serde(default)]
    pub hangout_link: Option<String>,
    #[serde(default)]
    pub html_link: Option<String>,
    #[serde(default)]
    pub self_rsvp: RsvpStatus,
    #[serde(default)]
    pub is_organizer: bool,
    #[serde(default)]
    pub organizer_email: Option<String>,
    #[serde(default)]
    pub attendees: Vec<Attendee>,
    #[serde(default)]
    pub conference_rooms: Vec<String>,
    #[serde(default)]
    pub conference_room_emails: Vec<String>,
    #[serde(default)]
    pub attachments: Vec<CalendarAttachment>,
    #[serde(default)]
    pub html_links: Vec<(String, String)>,
    #[serde(default)]
    pub color_id: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub guests_can_modify: bool,
    #[serde(default)]
    pub transparency: Option<String>,
}

impl CalendarEvent {
    /// Parse a single Google Calendar v3 Event JSON object.
    ///
    /// Returns `None` if `status == "cancelled"` or `id` is missing.
    pub fn from_api_json(
        val: &Value,
        master_recurrence_map: &HashMap<String, Vec<String>>,
    ) -> Option<Self> {
        if val.get("status").and_then(Value::as_str) == Some("cancelled") {
            return None;
        }
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();

        let event_type = val
            .get("eventType")
            .and_then(Value::as_str)
            .unwrap_or("default")
            .to_string();

        let default_summary = match event_type.as_str() {
            "outOfOffice" => "Out of Office",
            "focusTime" => "Focus Time",
            "workingLocation" => "Working Location",
            _ => "(No title)",
        };
        let summary = val
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_summary)
            .to_string();

        let raw_description = val
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);
        let html_links = raw_description
            .as_deref()
            .map(extract_html_links)
            .unwrap_or_default();
        let description = raw_description
            .as_deref()
            .map(clean_html_description)
            .filter(|s| !s.is_empty());

        let location = val
            .get("location")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let start_obj = val.get("start");
        let end_obj = val.get("end");
        let start_rfc3339 = start_obj
            .and_then(|s| s.get("dateTime"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let end_rfc3339 = end_obj
            .and_then(|e| e.get("dateTime"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let start_date = start_obj
            .and_then(|s| s.get("date"))
            .and_then(Value::as_str)
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
        let end_date = end_obj
            .and_then(|e| e.get("date"))
            .and_then(Value::as_str)
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
        let all_day = start_rfc3339.is_none() && start_date.is_some();

        // Working location properties
        let work_location = val
            .get("workingLocationProperties")
            .and_then(parse_work_location_props);

        // Out of office properties
        let (ooo_decline_mode, ooo_decline_message) = val
            .get("outOfOfficeProperties")
            .map(|ooo| {
                let mode = ooo
                    .get("autoDeclineMode")
                    .and_then(Value::as_str)
                    .map(OooDeclineMode::from_api);
                let msg = ooo
                    .get("declineMessage")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                (mode, msg)
            })
            .unwrap_or((None, None));

        let recurring_event_id = val
            .get("recurringEventId")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        let mut recurrence_rules: Vec<String> = val
            .get("recurrence")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if recurrence_rules.is_empty() {
            if let Some(ref master_id) = recurring_event_id {
                if let Some(rules) = master_recurrence_map.get(master_id) {
                    recurrence_rules = rules.clone();
                }
            }
        }

        // Video / Meet URL extraction
        let hangout_link = val
            .get("hangoutLink")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                val.get("conferenceData")
                    .and_then(|cd| cd.get("entryPoints"))
                    .and_then(Value::as_array)
                    .and_then(|eps| {
                        eps.iter().find_map(|ep| {
                            if ep.get("entryPointType").and_then(Value::as_str) == Some("video") {
                                ep.get("uri")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                            } else {
                                None
                            }
                        })
                    })
            })
            .or_else(|| {
                find_video_link_in_text(location.as_deref().unwrap_or(""))
                    .or_else(|| find_video_link_in_text(description.as_deref().unwrap_or("")))
            });

        let html_link = val
            .get("htmlLink")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        let organizer_obj = val.get("organizer");
        let is_organizer = organizer_obj
            .and_then(|o| o.get("self"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let organizer_email = organizer_obj
            .and_then(|o| o.get("email"))
            .and_then(Value::as_str)
            .map(ToString::to_string);

        // Split resource rooms from human attendees
        let mut attendees = Vec::new();
        let mut conference_rooms = Vec::new();
        let mut conference_room_emails = Vec::new();
        let mut self_rsvp_found: Option<RsvpStatus> = None;

        if let Some(arr) = val.get("attendees").and_then(Value::as_array) {
            for att in arr {
                let email = att
                    .get("email")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let display_name = att
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let is_resource = att
                    .get("resource")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || email.ends_with("@resource.calendar.google.com");

                if is_resource {
                    let room_label = display_name.clone().unwrap_or_else(|| email.clone());
                    if !room_label.is_empty() && !conference_rooms.contains(&room_label) {
                        conference_rooms.push(room_label);
                    }
                    if !email.is_empty() && !conference_room_emails.contains(&email) {
                        conference_room_emails.push(email);
                    }
                    continue;
                }

                let response_status = att
                    .get("responseStatus")
                    .and_then(Value::as_str)
                    .map(RsvpStatus::from_api)
                    .unwrap_or(RsvpStatus::NeedsAction);
                let is_self = att.get("self").and_then(Value::as_bool).unwrap_or(false);
                let att_org = att
                    .get("organizer")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let optional = att
                    .get("optional")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let comment = att
                    .get("comment")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                if is_self {
                    self_rsvp_found = Some(response_status);
                }

                attendees.push(Attendee {
                    email,
                    display_name,
                    response_status,
                    is_self,
                    is_organizer: att_org,
                    optional,
                    comment,
                });
            }
        }

        let self_rsvp = self_rsvp_found.unwrap_or(if is_organizer || attendees.is_empty() {
            RsvpStatus::Accepted
        } else {
            RsvpStatus::NeedsAction
        });

        let attachments = val
            .get("attachments")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let file_url = a
                            .get("fileUrl")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?
                            .to_string();
                        let title = a
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .unwrap_or_else(|| short_attachment_title(&file_url));
                        Some(CalendarAttachment { title, file_url })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let ical_uid = val
            .get("iCalUID")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let color_id = val
            .get("colorId")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let visibility = val
            .get("visibility")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let guests_can_modify = val
            .get("guestsCanModify")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let transparency = val
            .get("transparency")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        Some(Self {
            id,
            ical_uid,
            summary,
            description,
            location,
            start_rfc3339,
            end_rfc3339,
            start_date,
            end_date,
            all_day,
            event_type,
            work_location,
            ooo_decline_mode,
            ooo_decline_message,
            recurring_event_id,
            recurrence_rules,
            hangout_link,
            html_link,
            self_rsvp,
            is_organizer,
            organizer_email,
            attendees,
            conference_rooms,
            conference_room_emails,
            attachments,
            html_links,
            color_id,
            visibility,
            guests_can_modify,
            transparency,
        })
    }

    pub fn is_recurring(&self) -> bool {
        self.recurring_event_id.is_some() || !self.recurrence_rules.is_empty()
    }

    /// Series key for recurring events: `recurring_event_id` if present, otherwise `id`
    /// with any Google instance suffix `_RYYYYMMDDTHHMMSS...` or `_YYYYMMDDTHHMMSSZ` stripped.
    pub fn recurring_series_key(&self) -> String {
        if let Some(ref master) = self.recurring_event_id {
            return strip_recurring_suffix(master).to_string();
        }
        strip_recurring_suffix(&self.id).to_string()
    }

    /// Alias for [`CalendarEvent::recurring_series_key`].
    pub fn recurring_series_base_id(&self) -> String {
        self.recurring_series_key()
    }

    pub fn needs_rsvp(&self) -> bool {
        self.event_type == "default" && self.self_rsvp == RsvpStatus::NeedsAction
    }

    /// Whether this event is eligible for meeting start notifications, countdown badges,
    /// top alert banner, and T-0m modal alert.
    pub fn is_meeting_notification_eligible(&self) -> bool {
        !self.is_all_day_banner()
            && self.event_type == "default"
            && self.self_rsvp != RsvpStatus::Declined
    }

    pub fn start_local(&self) -> Option<DateTime<Tz>> {
        let s = self.start_rfc3339.as_deref()?;
        DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.with_timezone(&active_tz()))
    }

    pub fn end_local(&self) -> Option<DateTime<Tz>> {
        let s = self.end_rfc3339.as_deref()?;
        DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.with_timezone(&active_tz()))
    }

    /// True if this event should be shown in the All-Day banner strip rather than the hourly grid
    /// (true for all-day events, multi-day timed events spanning >= 24h, or working location items).
    pub fn is_all_day_banner(&self) -> bool {
        if self.all_day || self.event_type == "workingLocation" {
            return true;
        }
        if let (Some(s), Some(e)) = (self.start_local(), self.end_local()) {
            if (e - s) >= Duration::hours(24) {
                return true;
            }
        }
        false
    }

    /// Return `true` if this event occurs on `date` in the active timezone.
    pub fn occurs_on_date(&self, date: NaiveDate) -> bool {
        if self.all_day {
            let Some(sd) = self.start_date else {
                return false;
            };
            let ed = self.end_date.unwrap_or_else(|| sd + Duration::days(1));
            // Google Calendar all-day end dates are exclusive.
            if ed > sd {
                return date >= sd && date < ed;
            }
            return date == sd;
        }

        let Some(start) = self.start_local() else {
            return false;
        };
        let end = self.end_local().unwrap_or(start);
        let sd = start.date_naive();
        if end <= start {
            return date == sd;
        }
        let effective_end_date = if end.time() == NaiveTime::MIN {
            end.date_naive() - Duration::days(1)
        } else {
            end.date_naive()
        };
        date >= sd && date <= effective_end_date
    }

    /// Start time in minutes from midnight (`0..1440`) on `date` in the active timezone.
    pub fn start_minutes(&self, date: NaiveDate) -> u32 {
        if self.all_day {
            return 0;
        }
        let Some(start) = self.start_local() else {
            return 0;
        };
        if start.date_naive() < date {
            0
        } else {
            start.hour() * 60 + start.minute()
        }
    }

    /// End time in minutes from midnight (`0..=1440`) on `date` in the active timezone.
    pub fn end_minutes(&self, date: NaiveDate) -> u32 {
        if self.all_day {
            return 1440;
        }
        let Some(end) = self.end_local() else {
            return (self.start_minutes(date) + 30).min(1440);
        };
        let end_date = end.date_naive();
        if end_date > date {
            1440
        } else if end_date < date {
            0
        } else {
            let mins = end.hour() * 60 + end.minute();
            if mins == 0 {
                // Ended at 00:00 of `date`, unless it started at 00:00 too
                self.start_minutes(date)
            } else {
                mins
            }
        }
    }

    /// Human-readable time range in the active timezone (e.g. `"09:30–10:30"` or `"All day"`).
    pub fn time_range_display(&self) -> String {
        self.time_range_in_tz(active_tz())
    }

    /// Human-readable time range in the secondary timezone, if configured.
    pub fn secondary_time_range_display(&self) -> Option<String> {
        if self.all_day {
            return None;
        }
        let sec = secondary_tz()?;
        let base_start = self.start_local()?;
        let sec_start = base_start.with_timezone(&sec);
        let abbrev = tz_short_abbrev(sec, sec_start.date_naive());
        let range = self.time_range_in_tz(sec);
        let day_delta = (sec_start.date_naive() - base_start.date_naive()).num_days();
        let suffix = match day_delta {
            d if d > 0 => format!(" (+{d}d)"),
            d if d < 0 => format!(" ({d}d)"),
            _ => String::new(),
        };
        Some(format!("{range} {abbrev}{suffix}"))
    }

    /// Format this event's time range in `tz`.
    pub fn time_range_in_tz(&self, tz: Tz) -> String {
        if self.all_day {
            if let (Some(sd), Some(ed)) = (self.start_date, self.end_date) {
                let days = (ed - sd).num_days();
                if days > 1 {
                    let last = ed - Duration::days(1);
                    return format!(
                        "All day ({}–{})",
                        sd.format("%b %-d"),
                        last.format("%b %-d")
                    );
                }
            }
            return "All day".to_string();
        }
        let Some(start) = self
            .start_rfc3339
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&tz))
        else {
            return "All day".to_string();
        };
        let Some(end) = self
            .end_rfc3339
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&tz))
        else {
            return start.format("%H:%M").to_string();
        };
        if start.date_naive() == end.date_naive() {
            format!("{}–{}", start.format("%H:%M"), end.format("%H:%M"))
        } else {
            format!(
                "{}–{} (+{}d)",
                start.format("%H:%M"),
                end.format("%H:%M"),
                (end.date_naive() - start.date_naive()).num_days()
            )
        }
    }

    /// Compact label for the video link (e.g. `meet.google.com/abc-defg-hij`).
    pub fn short_meet_label(&self) -> Option<String> {
        let url = self.hangout_link.as_deref()?;
        let stripped = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let clean = stripped.split('?').next().unwrap_or(stripped);
        Some(clean.trim_end_matches('/').to_string())
    }

    /// All deduplicated attachments across Calendar API `attachments` + Google Docs/Sheets/Slides/Drive
    /// links extracted from HTML or plain description.
    pub fn all_attachments(&self) -> Vec<CalendarAttachment> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        for att in &self.attachments {
            let key = normalize_url_key(&att.file_url);
            if seen.insert(key) {
                out.push(att.clone());
            }
        }

        for (label, url) in &self.html_links {
            if is_google_workspace_doc_url(url) {
                let key = normalize_url_key(url);
                if seen.insert(key) {
                    let title = if label.trim().is_empty() || label == url {
                        short_attachment_title(url)
                    } else {
                        label.trim().to_string()
                    };
                    out.push(CalendarAttachment {
                        title,
                        file_url: url.clone(),
                    });
                }
            }
        }

        if let Some(ref desc) = self.description {
            for url in extract_plain_urls(desc) {
                if is_google_workspace_doc_url(&url) {
                    let key = normalize_url_key(&url);
                    if seen.insert(key) {
                        let title = short_attachment_title(&url);
                        out.push(CalendarAttachment {
                            title,
                            file_url: url,
                        });
                    }
                }
            }
        }

        out
    }

    /// Return `(accepted, tentative, declined, pending)` counts across human attendees.
    pub fn attendee_acceptance_counts(&self) -> (usize, usize, usize, usize) {
        let mut yes = 0usize;
        let mut maybe = 0usize;
        let mut no = 0usize;
        let mut pending = 0usize;
        for a in &self.attendees {
            match a.response_status {
                RsvpStatus::Accepted => yes += 1,
                RsvpStatus::Tentative => maybe += 1,
                RsvpStatus::Declined => no += 1,
                RsvpStatus::NeedsAction => pending += 1,
            }
        }
        (yes, maybe, no, pending)
    }

    /// Compact summary string of attendee acceptance counts (e.g. `"5 guests (3 yes, 1 maybe, 1 awaiting)"`).
    pub fn attendee_acceptance_summary(&self) -> Option<String> {
        let total = self.attendees.len();
        if total == 0 {
            return None;
        }
        let (yes, maybe, no, pending) = self.attendee_acceptance_counts();
        let mut parts = Vec::new();
        if yes > 0 {
            parts.push(format!("{yes} yes"));
        }
        if maybe > 0 {
            parts.push(format!("{maybe} maybe"));
        }
        if no > 0 {
            parts.push(format!("{no} no"));
        }
        if pending > 0 {
            parts.push(format!("{pending} awaiting"));
        }
        let noun = if total == 1 { "guest" } else { "guests" };
        if parts.is_empty() {
            Some(format!("{total} {noun}"))
        } else {
            Some(format!("{total} {noun} ({})", parts.join(", ")))
        }
    }

    /// Deduplicated list of non-URL locations (combining `location` and conference rooms).
    pub fn all_locations(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        if let Some(ref loc) = self.location {
            for part in loc.split(',') {
                let _ = part; // keep full address intact unless exact duplicate
            }
            let trimmed = loc.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
            {
                let key = trimmed.to_ascii_lowercase();
                if seen.insert(key) {
                    out.push(trimmed.to_string());
                }
            }
        }

        for room in &self.conference_rooms {
            let trimmed = room.trim();
            if !trimmed.is_empty() {
                let key = trimmed.to_ascii_lowercase();
                if seen.insert(key) {
                    out.push(trimmed.to_string());
                }
            }
        }

        out
    }

    /// Concise single-line display string for locations/rooms.
    pub fn display_location(&self) -> Option<String> {
        let locs = self.all_locations();
        if locs.is_empty() {
            None
        } else {
            Some(locs.join(" · "))
        }
    }

    /// Build a Google Maps search URL for a physical location string.
    pub fn google_maps_url_for_location(loc: &str) -> Option<String> {
        let trimmed = loc.trim();
        if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return None;
        }
        let mut url = Url::parse("https://www.google.com/maps/search/").ok()?;
        url.query_pairs_mut()
            .append_pair("api", "1")
            .append_pair("query", trimmed);
        Some(url.to_string())
    }

    /// Primary location + its Google Maps URL, if this event has a physical location.
    pub fn primary_location_maps_link(&self) -> Option<(String, String)> {
        let loc = self.all_locations().into_iter().next()?;
        let url = Self::google_maps_url_for_location(&loc)?;
        Some((loc, url))
    }
}

fn strip_recurring_suffix(id: &str) -> &str {
    // Google Calendar recurring instance IDs look like `<base>_20260401T170000Z`
    // or `<base>_R20260401T170000`.
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"_(?:R)?\d{8}(?:T\d{6}Z?)?$").expect("valid recurring suffix regex")
    });
    if let Some(m) = re.find(id) {
        &id[..m.start()]
    } else {
        id
    }
}

fn parse_work_location_props(props: &Value) -> Option<WorkLocationType> {
    let kind = props.get("type").and_then(Value::as_str)?;
    match kind {
        "homeOffice" => Some(WorkLocationType::Home),
        "officeLocation" => {
            let label = props
                .get("officeLocation")
                .and_then(|o| {
                    o.get("label")
                        .or_else(|| o.get("buildingId"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("")
                .trim()
                .to_string();
            Some(WorkLocationType::Office(label))
        }
        "customLocation" => {
            let label = props
                .get("customLocation")
                .and_then(|c| c.get("label").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            Some(WorkLocationType::Custom(label))
        }
        _ => None,
    }
}

fn find_video_link_in_text(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"https?://(?:meet\.google\.com/[a-z0-9-]+|(?:[a-z0-9-]+\.)?zoom\.us/j/\S+|teams\.microsoft\.com/l/meetup-join/\S+)",
        )
        .expect("valid video link regex")
    });
    re.find(text).map(|m| {
        m.as_str()
            .trim_end_matches(['.', ',', ';', ')', ']', '>', '"', '\''])
            .to_string()
    })
}

fn extract_html_links(html: &str) -> Vec<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\s+[^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#)
            .expect("valid anchor regex")
    });
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for cap in re.captures_iter(html) {
        let url = decode_html_entities(cap[1].trim());
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        let label = strip_html_tags(&cap[2]);
        let label = decode_html_entities(&label).trim().to_string();
        if seen.insert(url.clone()) {
            links.push((if label.is_empty() { url.clone() } else { label }, url));
        }
    }
    links
}

fn strip_html_tags(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("valid tag regex"));
    re.replace_all(s, "").into_owned()
}

fn decode_html_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

/// Convert HTML calendar description into clean readable plain text.
pub fn clean_html_description(raw: &str) -> String {
    static BR_RE: OnceLock<Regex> = OnceLock::new();
    static P_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
    static LI_RE: OnceLock<Regex> = OnceLock::new();
    let br_re = BR_RE.get_or_init(|| Regex::new(r"(?i)<br\s*/?>").expect("br regex"));
    let p_close_re = P_CLOSE_RE
        .get_or_init(|| Regex::new(r"(?i)</(?:p|div|li|tr|h[1-6])>").expect("block close regex"));
    let li_re = LI_RE.get_or_init(|| Regex::new(r"(?i)<li(?:\s+[^>]*)?>").expect("li regex"));

    let step1 = br_re.replace_all(raw, "\n");
    let step2 = li_re.replace_all(&step1, "• ");
    let step3 = p_close_re.replace_all(&step2, "\n");
    let stripped = strip_html_tags(&step3);
    let decoded = decode_html_entities(&stripped);

    // Collapse runs of blank lines while preserving intentional paragraph breaks.
    let mut out_lines = Vec::new();
    let mut prev_blank = true;
    for line in decoded.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !prev_blank {
                out_lines.push(String::new());
                prev_blank = true;
            }
        } else {
            out_lines.push(trimmed.to_string());
            prev_blank = false;
        }
    }
    while out_lines.last().is_some_and(String::is_empty) {
        out_lines.pop();
    }
    out_lines.join("\n")
}

fn extract_plain_urls(text: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"https?://[^\s<>()]+").expect("url regex"));
    re.find_iter(text)
        .map(|m| {
            m.as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '>'])
                .to_string()
        })
        .collect()
}

fn is_google_workspace_doc_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://docs.google.com/")
        || lower.starts_with("https://drive.google.com/")
        || lower.starts_with("https://sheets.google.com/")
        || lower.starts_with("https://slides.google.com/")
}

fn normalize_url_key(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .split('#')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase()
}

fn short_attachment_title(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if lower.contains("docs.google.com/document") {
        "Google Doc".to_string()
    } else if lower.contains("docs.google.com/spreadsheets") {
        "Google Sheet".to_string()
    } else if lower.contains("docs.google.com/presentation") {
        "Google Slides".to_string()
    } else if lower.contains("drive.google.com") {
        "Google Drive File".to_string()
    } else {
        url.strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url)
            .chars()
            .take(40)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Recurrence Formatting
// ---------------------------------------------------------------------------

fn parse_rrule_parts(rules: &[String]) -> Option<HashMap<String, String>> {
    let rule = rules.iter().find_map(|r| {
        let trimmed = r.trim();
        trimmed
            .strip_prefix("RRULE:")
            .or_else(|| trimmed.strip_prefix("rrule:"))
            .or_else(|| {
                if trimmed.contains("FREQ=") {
                    Some(trimmed)
                } else {
                    None
                }
            })
    })?;
    let mut map = HashMap::new();
    for pair in rule.split(';') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(k.trim().to_ascii_uppercase(), v.trim().to_ascii_uppercase());
        }
    }
    if map.contains_key("FREQ") {
        Some(map)
    } else {
        None
    }
}

fn format_byday_list(byday: &str) -> String {
    byday
        .split(',')
        .map(|token| {
            let trimmed = token.trim();
            let code =
                trimmed.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-' || c == '+');
            match code {
                "MO" => "Mon",
                "TU" => "Tue",
                "WE" => "Wed",
                "TH" => "Thu",
                "FR" => "Fri",
                "SA" => "Sat",
                "SU" => "Sun",
                other => other,
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Short RRULE badge label (e.g. `"Daily"`, `"Weekdays"`, `"Weekly"`, `"Biweekly"`, `"Monthly"`, `"Yearly"`).
pub fn summarize_rrule_short(rules: &[String]) -> Option<String> {
    let map = parse_rrule_parts(rules)?;
    let freq = map.get("FREQ")?.as_str();
    let interval: u32 = map
        .get("INTERVAL")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let byday = map.get("BYDAY").map(String::as_str);

    let text = match (freq, interval, byday) {
        ("DAILY", 1, _) => "Daily".to_string(),
        ("DAILY", n, _) => format!("Every {n}d"),
        ("WEEKLY", 1, Some("MO,TU,WE,TH,FR")) => "Weekdays".to_string(),
        ("WEEKLY", 1, _) => "Weekly".to_string(),
        ("WEEKLY", 2, _) => "Biweekly".to_string(),
        ("WEEKLY", n, _) => format!("Every {n}w"),
        ("MONTHLY", 1, _) => "Monthly".to_string(),
        ("MONTHLY", n, _) => format!("Every {n}mo"),
        ("YEARLY", 1, _) => "Yearly".to_string(),
        ("YEARLY", n, _) => format!("Every {n}y"),
        _ => "Repeats".to_string(),
    };
    Some(text)
}

/// Full human-readable RRULE description (e.g. `"Weekly on Mon, Wed, Fri"`, `"Every 2 weeks until Dec 31, 2026"`).
pub fn format_rrule_human(rules: &[String]) -> Option<String> {
    let map = parse_rrule_parts(rules)?;
    let freq = map.get("FREQ")?.as_str();
    let interval: u32 = map
        .get("INTERVAL")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let byday = map.get("BYDAY").map(String::as_str);

    let mut base = match (freq, interval, byday) {
        ("DAILY", 1, _) => "Daily".to_string(),
        ("DAILY", n, _) => format!("Every {n} days"),
        ("WEEKLY", 1, Some("MO,TU,WE,TH,FR")) => "Every weekday (Mon–Fri)".to_string(),
        ("WEEKLY", 1, Some(days)) => format!("Weekly on {}", format_byday_list(days)),
        ("WEEKLY", 1, None) => "Weekly".to_string(),
        ("WEEKLY", 2, Some(days)) => format!("Every 2 weeks on {}", format_byday_list(days)),
        ("WEEKLY", 2, None) => "Every 2 weeks".to_string(),
        ("WEEKLY", n, Some(days)) => format!("Every {n} weeks on {}", format_byday_list(days)),
        ("WEEKLY", n, None) => format!("Every {n} weeks"),
        ("MONTHLY", 1, Some(days)) => format!("Monthly on {}", format_byday_list(days)),
        ("MONTHLY", 1, None) => "Monthly".to_string(),
        ("MONTHLY", n, _) => format!("Every {n} months"),
        ("YEARLY", 1, _) => "Yearly".to_string(),
        ("YEARLY", n, _) => format!("Every {n} years"),
        _ => "Repeats".to_string(),
    };

    if let Some(count) = map.get("COUNT") {
        base.push_str(&format!(", {count} times"));
    } else if let Some(until) = map.get("UNTIL") {
        if until.len() >= 8 {
            if let Ok(d) = NaiveDate::parse_from_str(&until[..8], "%Y%m%d") {
                base.push_str(&format!(", until {}", d.format("%b %-d, %Y")));
            }
        }
    }

    Some(base)
}

// ---------------------------------------------------------------------------
// Conflict & Countdown Helpers
// ---------------------------------------------------------------------------

/// Compute IDs of timed, non-declined, non-transparent, non-working-location events
/// that overlap with at least one other such event on `date`.
pub fn compute_conflicting_ids(events: &[CalendarEvent], date: NaiveDate) -> HashSet<String> {
    let timed: Vec<(&str, u32, u32)> = events
        .iter()
        .filter(|ev| {
            !ev.is_all_day_banner()
                && ev.event_type != "workingLocation"
                && ev.self_rsvp != RsvpStatus::Declined
                && ev.transparency.as_deref() != Some("transparent")
                && ev.occurs_on_date(date)
        })
        .map(|ev| {
            let s = ev.start_minutes(date);
            let e = ev.end_minutes(date).max(s + 1);
            (ev.id.as_str(), s, e)
        })
        .collect();

    let mut conflicts = HashSet::new();
    for i in 0..timed.len() {
        for j in (i + 1)..timed.len() {
            let (id_a, sa, ea) = timed[i];
            let (id_b, sb, eb) = timed[j];
            if sa < eb && sb < ea {
                conflicts.insert(id_a.to_string());
                conflicts.insert(id_b.to_string());
            }
        }
    }
    conflicts
}

/// Find the next upcoming (or currently-in-progress) non-declined timed meeting today
/// and return `(event, minutes_until_start)` where negative means already started.
pub fn upcoming_meeting_countdown_minutes(
    events: &[CalendarEvent],
    now: DateTime<Tz>,
) -> Option<(&CalendarEvent, i64)> {
    let today = now.date_naive();
    let mut best: Option<(&CalendarEvent, i64)> = None;

    for ev in events {
        if !ev.is_meeting_notification_eligible() {
            continue;
        }
        let Some(start) = ev.start_local() else {
            continue;
        };
        let end = ev.end_local().unwrap_or(start + Duration::minutes(30));
        if end <= now {
            continue;
        }
        if start.date_naive() != today && start > now {
            continue;
        }
        let mins_until = (start - now).num_minutes();
        match best {
            None => best = Some((ev, mins_until)),
            Some((_, best_mins)) => {
                // Prefer soonest upcoming (>= 0) over already started, or earliest upcoming
                let better = match (mins_until >= 0, best_mins >= 0) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => mins_until < best_mins,
                };
                if better {
                    best = Some((ev, mins_until));
                }
            }
        }
    }

    best
}

// ---------------------------------------------------------------------------
// Event Authoring Draft (`a` / `A` / `X` / `e` / `$EDITOR`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFormSnapshot {
    pub is_ooo: bool,
    pub title: String,
    pub date_str: String,
    pub end_date_str: String,
    pub start_time_str: String,
    pub end_time_str: String,
    pub recurrence_preset: RecurrencePreset,
    pub by_days: [bool; 7],
    pub custom_rrule: String,
    pub attendees_str: String,
    pub location: String,
    pub attach_gvc: bool,
    pub description: String,
    pub ooo_auto_decline: bool,
    pub ooo_decline_mode: OooDeclineMode,
    pub ooo_decline_message: String,
    pub guests_can_modify: bool,
}

#[derive(Debug, Clone)]
pub struct EventFormDraft {
    pub editing_event_id: Option<String>,
    pub recurring_master_id: Option<String>,
    pub edit_master_series: bool,
    pub existing_hangout_link: Option<String>,
    pub is_ooo: bool,
    pub title: String,
    pub date_str: String,
    pub end_date_str: String,
    pub start_time_str: String,
    pub end_time_str: String,
    pub recurrence_preset: RecurrencePreset,
    pub by_days: [bool; 7],
    pub custom_rrule: String,
    pub attendees_str: String,
    pub location: String,
    pub attach_gvc: bool,
    pub description: String,
    pub ooo_auto_decline: bool,
    pub ooo_decline_mode: OooDeclineMode,
    pub ooo_decline_message: String,
    pub guests_can_modify: bool,
    pub initial_snapshot: EventFormSnapshot,
}

const BYDAY_CODES: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

impl EventFormDraft {
    pub fn snapshot(&self) -> EventFormSnapshot {
        EventFormSnapshot {
            is_ooo: self.is_ooo,
            title: self.title.clone(),
            date_str: self.date_str.clone(),
            end_date_str: self.end_date_str.clone(),
            start_time_str: self.start_time_str.clone(),
            end_time_str: self.end_time_str.clone(),
            recurrence_preset: self.recurrence_preset.clone(),
            by_days: self.by_days,
            custom_rrule: self.custom_rrule.clone(),
            attendees_str: self.attendees_str.clone(),
            location: self.location.clone(),
            attach_gvc: self.attach_gvc,
            description: self.description.clone(),
            ooo_auto_decline: self.ooo_auto_decline,
            ooo_decline_mode: self.ooo_decline_mode,
            ooo_decline_message: self.ooo_decline_message.clone(),
            guests_can_modify: self.guests_can_modify,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.snapshot() != self.initial_snapshot
    }

    pub fn new_for_date(date: NaiveDate, recurring: bool) -> Self {
        let now = now_local();
        let next_hour = ((now.hour() + 1) % 24).clamp(8, 22);
        let end_hour = (next_hour + 1).min(23);
        let date_str = date.format("%Y-%m-%d").to_string();
        let mut by_days = [false; 7];
        by_days[date.weekday().num_days_from_monday() as usize] = true;

        let mut draft = Self {
            editing_event_id: None,
            recurring_master_id: None,
            edit_master_series: false,
            existing_hangout_link: None,
            is_ooo: false,
            title: String::new(),
            date_str: date_str.clone(),
            end_date_str: date_str,
            start_time_str: format!("{next_hour:02}:00"),
            end_time_str: format!("{end_hour:02}:00"),
            recurrence_preset: if recurring {
                RecurrencePreset::Weekly
            } else {
                RecurrencePreset::None
            },
            by_days,
            custom_rrule: String::new(),
            attendees_str: String::new(),
            location: String::new(),
            attach_gvc: true,
            description: String::new(),
            ooo_auto_decline: true,
            ooo_decline_mode: OooDeclineMode::NewAndExisting,
            ooo_decline_message: "Declined because I am out of office.".to_string(),
            guests_can_modify: true,
            initial_snapshot: EventFormSnapshot {
                is_ooo: false,
                title: String::new(),
                date_str: String::new(),
                end_date_str: String::new(),
                start_time_str: String::new(),
                end_time_str: String::new(),
                recurrence_preset: RecurrencePreset::None,
                by_days: [false; 7],
                custom_rrule: String::new(),
                attendees_str: String::new(),
                location: String::new(),
                attach_gvc: true,
                description: String::new(),
                ooo_auto_decline: true,
                ooo_decline_mode: OooDeclineMode::NewAndExisting,
                ooo_decline_message: String::new(),
                guests_can_modify: true,
            },
        };
        draft.initial_snapshot = draft.snapshot();
        draft
    }

    pub fn new_ooo_for_date(date: NaiveDate) -> Self {
        let mut draft = Self::new_for_date(date, false);
        draft.is_ooo = true;
        draft.title = "Out of Office".to_string();
        draft.start_time_str = "00:00".to_string();
        draft.end_time_str = "24:00".to_string();
        draft.attach_gvc = false;
        draft.ooo_auto_decline = true;
        draft.ooo_decline_mode = OooDeclineMode::NewAndExisting;
        draft.ooo_decline_message = "Declined because I am out of office.".to_string();
        draft.initial_snapshot = draft.snapshot();
        draft
    }

    pub fn from_event(ev: &CalendarEvent, edit_master_series: bool) -> Self {
        let is_ooo = ev.event_type == "outOfOffice";
        let (date_str, end_date_str, start_time_str, end_time_str) = if ev.all_day {
            let sd = ev.start_date.unwrap_or_else(|| now_local().date_naive());
            let ed_excl = ev.end_date.unwrap_or_else(|| sd + Duration::days(1));
            let ed_incl = if ed_excl > sd {
                ed_excl - Duration::days(1)
            } else {
                sd
            };
            (
                sd.format("%Y-%m-%d").to_string(),
                ed_incl.format("%Y-%m-%d").to_string(),
                "00:00".to_string(),
                "24:00".to_string(),
            )
        } else {
            let s = ev.start_local().unwrap_or_else(now_local);
            let e = ev.end_local().unwrap_or_else(|| s + Duration::hours(1));
            (
                s.date_naive().format("%Y-%m-%d").to_string(),
                e.date_naive().format("%Y-%m-%d").to_string(),
                s.format("%H:%M").to_string(),
                e.format("%H:%M").to_string(),
            )
        };

        let (recurrence_preset, by_days, custom_rrule) =
            parse_rrule_to_preset(&ev.recurrence_rules);

        let attendees_str = ev
            .attendees
            .iter()
            .filter(|a| !a.is_self && !a.email.trim().is_empty())
            .map(|a| a.email.trim())
            .collect::<Vec<_>>()
            .join(", ");

        let ooo_mode = ev.ooo_decline_mode.unwrap_or(OooDeclineMode::DeclineNone);
        let ooo_auto_decline = ooo_mode != OooDeclineMode::DeclineNone;
        let ooo_decline_message = ev
            .ooo_decline_message
            .clone()
            .unwrap_or_else(|| "Declined because I am out of office.".to_string());

        let mut draft = Self {
            editing_event_id: Some(ev.id.clone()),
            recurring_master_id: ev.recurring_event_id.clone(),
            edit_master_series,
            existing_hangout_link: ev.hangout_link.clone(),
            is_ooo,
            title: ev.summary.clone(),
            date_str,
            end_date_str,
            start_time_str,
            end_time_str,
            recurrence_preset,
            by_days,
            custom_rrule,
            attendees_str,
            location: ev.location.clone().unwrap_or_default(),
            attach_gvc: ev.hangout_link.is_some(),
            description: ev.description.clone().unwrap_or_default(),
            ooo_auto_decline,
            ooo_decline_mode: if ooo_auto_decline {
                ooo_mode
            } else {
                OooDeclineMode::NewAndExisting
            },
            ooo_decline_message,
            guests_can_modify: ev.guests_can_modify,
            initial_snapshot: EventFormSnapshot {
                is_ooo: false,
                title: String::new(),
                date_str: String::new(),
                end_date_str: String::new(),
                start_time_str: String::new(),
                end_time_str: String::new(),
                recurrence_preset: RecurrencePreset::None,
                by_days: [false; 7],
                custom_rrule: String::new(),
                attendees_str: String::new(),
                location: String::new(),
                attach_gvc: false,
                description: String::new(),
                ooo_auto_decline: false,
                ooo_decline_mode: OooDeclineMode::DeclineNone,
                ooo_decline_message: String::new(),
                guests_can_modify: false,
            },
        };
        draft.initial_snapshot = draft.snapshot();
        draft
    }

    pub fn toggle_ooo(&mut self) {
        self.is_ooo = !self.is_ooo;
        if self.is_ooo {
            if self.title.trim().is_empty() {
                self.title = "Out of Office".to_string();
            }
            if self.end_date_str.trim().is_empty() {
                self.end_date_str = self.date_str.clone();
            }
            self.start_time_str = "00:00".to_string();
            self.end_time_str = "24:00".to_string();
        } else if self.title.trim() == "Out of Office" {
            self.title.clear();
        }
    }

    /// Build the effective `RRULE:...` string from preset + `by_days` + `custom_rrule`.
    pub fn effective_rrule(&self) -> Option<String> {
        if self.is_ooo {
            return None;
        }
        let days_csv = || -> Option<String> {
            let selected: Vec<&str> = self
                .by_days
                .iter()
                .enumerate()
                .filter_map(|(i, &on)| if on { Some(BYDAY_CODES[i]) } else { None })
                .collect();
            if selected.is_empty() {
                None
            } else {
                Some(selected.join(","))
            }
        };
        match &self.recurrence_preset {
            RecurrencePreset::None => None,
            RecurrencePreset::Daily => Some("RRULE:FREQ=DAILY".to_string()),
            RecurrencePreset::EveryWeekday => {
                Some("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_string())
            }
            RecurrencePreset::Weekly => match days_csv() {
                Some(csv) => Some(format!("RRULE:FREQ=WEEKLY;BYDAY={csv}")),
                None => Some("RRULE:FREQ=WEEKLY".to_string()),
            },
            RecurrencePreset::Biweekly => match days_csv() {
                Some(csv) => Some(format!("RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY={csv}")),
                None => Some("RRULE:FREQ=WEEKLY;INTERVAL=2".to_string()),
            },
            RecurrencePreset::Monthly => Some("RRULE:FREQ=MONTHLY".to_string()),
            RecurrencePreset::Custom(_) => {
                let raw = self.custom_rrule.trim();
                if raw.is_empty() {
                    None
                } else if raw.starts_with("RRULE:") {
                    Some(raw.to_string())
                } else {
                    Some(format!("RRULE:{raw}"))
                }
            }
        }
    }

    /// Parse & validate `(start_rfc3339, end_rfc3339)` in `tz`.
    pub fn to_local_rfc3339_pair(&self, tz: Tz) -> Result<(String, String)> {
        let start_date = NaiveDate::parse_from_str(self.date_str.trim(), "%Y-%m-%d")
            .with_context(|| format!("invalid start date `{}` (use YYYY-MM-DD)", self.date_str))?;
        let end_date = if self.is_ooo || !self.end_date_str.trim().is_empty() {
            NaiveDate::parse_from_str(self.end_date_str.trim(), "%Y-%m-%d").unwrap_or(start_date)
        } else {
            start_date
        };

        let (start_d, start_t) = parse_form_time(start_date, &self.start_time_str)
            .with_context(|| format!("invalid start time `{}` (use HH:MM)", self.start_time_str))?;
        let (end_d, end_t) = parse_form_time(end_date, &self.end_time_str)
            .with_context(|| format!("invalid end time `{}` (use HH:MM)", self.end_time_str))?;

        let start_rfc = local_datetime_to_rfc3339(start_d, start_t, tz);
        let end_rfc = local_datetime_to_rfc3339(end_d, end_t, tz);

        let s_dt = DateTime::parse_from_rfc3339(&start_rfc)?;
        let e_dt = DateTime::parse_from_rfc3339(&end_rfc)?;
        if e_dt <= s_dt {
            anyhow::bail!("end time must be after start time");
        }
        Ok((start_rfc, end_rfc))
    }

    /// Serialize this draft into editable Markdown with YAML-style frontmatter for `$EDITOR`.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("---\n");
        out.push_str(&format!("title: {}\n", self.title));
        out.push_str(&format!(
            "type: {}\n",
            if self.is_ooo { "ooo" } else { "event" }
        ));
        out.push_str(&format!("date: {}\n", self.date_str));
        if self.is_ooo || self.end_date_str != self.date_str {
            out.push_str(&format!("end_date: {}\n", self.end_date_str));
        }
        out.push_str(&format!("start: {}\n", self.start_time_str));
        out.push_str(&format!("end: {}\n", self.end_time_str));
        if self.is_ooo {
            let mode = if self.ooo_auto_decline {
                self.ooo_decline_mode.as_api()
            } else {
                OooDeclineMode::DeclineNone.as_api()
            };
            out.push_str(&format!("ooo_decline_mode: {mode}\n"));
            out.push_str(&format!(
                "ooo_decline_message: {}\n",
                self.ooo_decline_message
            ));
        } else {
            if let Some(rrule) = self.effective_rrule() {
                out.push_str(&format!("recurrence: {rrule}\n"));
            } else {
                out.push_str("recurrence: \n");
            }
            out.push_str(&format!("attendees: {}\n", self.attendees_str));
            out.push_str(&format!("location: {}\n", self.location));
            out.push_str(&format!(
                "meet: {}\n",
                if self.attach_gvc { "true" } else { "false" }
            ));
        }
        out.push_str("---\n\n");
        if !self.description.is_empty() {
            out.push_str(&self.description);
            if !self.description.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }

    /// Parse edited Markdown frontmatter + description back into this draft.
    pub fn apply_markdown(&mut self, md: &str) -> Result<()> {
        let trimmed = md.trim_start();
        let (frontmatter, body) = if let Some(rest) = trimmed.strip_prefix("---") {
            let rest = rest
                .strip_prefix('\n')
                .or_else(|| rest.strip_prefix("\r\n"))
                .unwrap_or(rest);
            if let Some(end_idx) = rest.find("\n---") {
                let fm = &rest[..end_idx];
                let after = &rest[end_idx + 4..];
                let body = after
                    .strip_prefix("\r\n")
                    .or_else(|| after.strip_prefix('\n'))
                    .unwrap_or(after);
                (Some(fm), body)
            } else {
                (None, md)
            }
        } else {
            (None, md)
        };

        if let Some(fm) = frontmatter {
            let mut end_date_seen = false;
            for line in fm.lines() {
                let Some((k, v)) = line.split_once(':') else {
                    continue;
                };
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                match key.as_str() {
                    "title" | "summary" => self.title = val.to_string(),
                    "type" => {
                        self.is_ooo = matches!(
                            val.to_ascii_lowercase().as_str(),
                            "ooo" | "outofoffice" | "out_of_office"
                        );
                    }
                    "date" | "start_date" => {
                        self.date_str = val.to_string();
                        if !end_date_seen {
                            self.end_date_str = val.to_string();
                        }
                    }
                    "end_date" => {
                        self.end_date_str = val.to_string();
                        end_date_seen = true;
                    }
                    "start" | "start_time" => self.start_time_str = val.to_string(),
                    "end" | "end_time" => self.end_time_str = val.to_string(),
                    "recurrence" | "rrule" => {
                        if val.is_empty() || val.eq_ignore_ascii_case("none") {
                            self.recurrence_preset = RecurrencePreset::None;
                            self.custom_rrule.clear();
                        } else {
                            let (preset, days, custom) = parse_rrule_to_preset(&[val.to_string()]);
                            self.recurrence_preset = preset;
                            self.by_days = days;
                            self.custom_rrule = custom;
                        }
                    }
                    "attendees" => self.attendees_str = val.to_string(),
                    "location" => self.location = val.to_string(),
                    "meet" | "gvc" => {
                        self.attach_gvc = matches!(
                            val.to_ascii_lowercase().as_str(),
                            "true" | "yes" | "on" | "1"
                        );
                    }
                    "ooo_decline_mode" => {
                        let mode = OooDeclineMode::from_api(val);
                        if mode == OooDeclineMode::DeclineNone {
                            self.ooo_auto_decline = false;
                        } else {
                            self.ooo_auto_decline = true;
                            self.ooo_decline_mode = mode;
                        }
                    }
                    "ooo_decline_message" => self.ooo_decline_message = val.to_string(),
                    _ => {}
                }
            }
        }

        self.description = body.trim().to_string();
        Ok(())
    }
}

fn parse_form_time(date: NaiveDate, raw: &str) -> Result<(NaiveDate, NaiveTime)> {
    let trimmed = raw.trim();
    if trimmed == "24:00" {
        return Ok((date + Duration::days(1), NaiveTime::MIN));
    }
    let t = NaiveTime::parse_from_str(trimmed, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(trimmed, "%H:%M:%S"))
        .with_context(|| format!("expected HH:MM, got `{trimmed}`"))?;
    Ok((date, t))
}

fn parse_rrule_to_preset(rules: &[String]) -> (RecurrencePreset, [bool; 7], String) {
    let Some(map) = parse_rrule_parts(rules) else {
        return (RecurrencePreset::None, [false; 7], String::new());
    };
    let freq = map.get("FREQ").map(String::as_str).unwrap_or("");
    let interval: u32 = map
        .get("INTERVAL")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let byday = map.get("BYDAY").map(String::as_str);
    let has_extra =
        map.contains_key("COUNT") || map.contains_key("UNTIL") || map.contains_key("BYMONTHDAY");

    let mut days = [false; 7];
    if let Some(bd) = byday {
        for tok in bd.split(',') {
            if let Some(idx) = BYDAY_CODES.iter().position(|&c| c == tok.trim()) {
                days[idx] = true;
            }
        }
    }

    if has_extra {
        let raw = rules.first().cloned().unwrap_or_default();
        return (RecurrencePreset::Custom(raw.clone()), days, raw);
    }

    match (freq, interval, byday) {
        ("DAILY", 1, None) => (RecurrencePreset::Daily, days, String::new()),
        ("WEEKLY", 1, Some("MO,TU,WE,TH,FR")) => {
            (RecurrencePreset::EveryWeekday, days, String::new())
        }
        ("WEEKLY", 1, _) => (RecurrencePreset::Weekly, days, String::new()),
        ("WEEKLY", 2, _) => (RecurrencePreset::Biweekly, days, String::new()),
        ("MONTHLY", 1, None) => (RecurrencePreset::Monthly, days, String::new()),
        _ => {
            let raw = rules.first().cloned().unwrap_or_default();
            (RecurrencePreset::Custom(raw.clone()), days, raw)
        }
    }
}

// ---------------------------------------------------------------------------
// Cache & State Persistence (Atomic .tmp + rename)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CalendarCacheFile {
    #[serde(default)]
    pub events: Vec<CalendarEvent>,
    #[serde(default)]
    pub master_recurrence: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub working_hours: WorkingHoursSchedule,
    #[serde(default)]
    pub year_summaries: HashMap<i32, HashMap<String, YearDaySummary>>,
    #[serde(default)]
    pub user_email: Option<String>,
    #[serde(default)]
    pub user_timezone: Option<String>,
    #[serde(default)]
    pub secondary_timezone: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub last_synced_rfc3339: Option<String>,
}

impl CalendarCacheFile {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_json_atomic(path, self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarStateFile {
    #[serde(default)]
    pub view: CalendarView,
    #[serde(default)]
    pub seven_day_mode: bool,
    #[serde(default = "default_show_declined")]
    pub show_declined: bool,
    #[serde(default = "default_rows_per_hour")]
    pub rows_per_hour: u16,
    #[serde(default = "default_schedule_cozy")]
    pub schedule_cozy: bool,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub secondary_timezone: Option<String>,
}

fn default_show_declined() -> bool {
    true
}

fn default_schedule_cozy() -> bool {
    true
}

fn default_rows_per_hour() -> u16 {
    4
}

impl Default for CalendarStateFile {
    fn default() -> Self {
        Self {
            view: CalendarView::Week,
            seven_day_mode: false,
            show_declined: true,
            rows_per_hour: 4,
            schedule_cozy: true,
            timezone: None,
            secondary_timezone: None,
        }
    }
}

impl CalendarStateFile {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_json_atomic(path, self)
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent dir {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(value).context("failed to serialize JSON")?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, json).with_context(|| format!("failed to write temp {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to atomically replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn tz_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_tz_handles_prefixes_abbrevs_and_iana() {
        assert_eq!(parse_tz("UTC"), Some(chrono_tz::Etc::UTC));
        assert_eq!(parse_tz("TZ=PT"), Some(chrono_tz::America::Los_Angeles));
        assert_eq!(parse_tz("PDT"), Some(chrono_tz::America::Los_Angeles));
        assert_eq!(parse_tz("EST"), Some(chrono_tz::America::New_York));
        assert_eq!(parse_tz("CT"), Some(chrono_tz::America::Chicago));
        assert_eq!(parse_tz("MDT"), Some(chrono_tz::America::Denver));
        assert_eq!(parse_tz("HKT"), Some(chrono_tz::Asia::Hong_Kong));
        assert_eq!(parse_tz("CST"), Some(chrono_tz::Asia::Shanghai));
        assert_eq!(parse_tz("JST"), Some(chrono_tz::Asia::Tokyo));
        assert_eq!(parse_tz("SGT"), Some(chrono_tz::Asia::Singapore));
        assert_eq!(parse_tz("BST"), Some(chrono_tz::Europe::London));
        assert_eq!(parse_tz("CEST"), Some(chrono_tz::Europe::Zurich));
        assert_eq!(
            parse_tz("america/los_angeles"),
            Some(chrono_tz::America::Los_Angeles)
        );
        assert_eq!(parse_tz("Asia/Hong_Kong"), Some(chrono_tz::Asia::Hong_Kong));
        assert_eq!(parse_tz("Not/A_Zone"), None);
    }

    #[test]
    fn same_timezone_and_utc_offset_formatting() {
        assert!(same_timezone(
            chrono_tz::America::Los_Angeles,
            chrono_tz::US::Pacific
        ));
        assert!(!same_timezone(
            chrono_tz::America::Los_Angeles,
            chrono_tz::America::New_York
        ));
        assert_eq!(format_utc_offset(0), "UTC");
        assert_eq!(format_utc_offset(-8 * 3600), "UTC-8");
        assert_eq!(format_utc_offset(8 * 3600), "UTC+8");
        assert_eq!(format_utc_offset(5 * 3600 + 30 * 60), "UTC+5:30");
    }

    #[test]
    fn dst_safe_local_datetime_and_grid_slot_rollover() {
        // Spring-forward gap in America/Los_Angeles: 2026-03-08 02:30 does not exist -> shifts to 03:30-07:00
        let gap_date = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        let gap_time = NaiveTime::from_hms_opt(2, 30, 0).unwrap();
        let rfc = local_datetime_to_rfc3339(gap_date, gap_time, chrono_tz::America::Los_Angeles);
        assert!(rfc.contains("03:30:00-07:00"), "got {rfc}");

        // Fall-back fold: 2026-11-01 01:30 occurs twice -> picks earlier (-07:00)
        let fold_date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let fold_time = NaiveTime::from_hms_opt(1, 30, 0).unwrap();
        let fold_rfc =
            local_datetime_to_rfc3339(fold_date, fold_time, chrono_tz::America::Los_Angeles);
        assert!(fold_rfc.contains("01:30:00-07:00"), "got {fold_rfc}");

        // Grid slot conversion with +1 day rollover: 10:00 PDT (-07:00) -> 01:00 HKT (+08:00) next day
        let summer = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let (h, m, delta) = convert_grid_slot_to_tz(
            summer,
            chrono_tz::America::Los_Angeles,
            10 * 60,
            chrono_tz::Asia::Hong_Kong,
        );
        assert_eq!((h, m, delta), (1, 0, 1));
    }

    #[test]
    fn rrule_short_and_human_formatting() {
        assert_eq!(
            summarize_rrule_short(&["RRULE:FREQ=DAILY".to_string()]).as_deref(),
            Some("Daily")
        );
        assert_eq!(
            summarize_rrule_short(&["RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_string()])
                .as_deref(),
            Some("Weekdays")
        );
        assert_eq!(
            summarize_rrule_short(&["RRULE:FREQ=WEEKLY;INTERVAL=2".to_string()]).as_deref(),
            Some("Biweekly")
        );
        assert_eq!(
            format_rrule_human(&[
                "RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR;UNTIL=20261231T235959Z".to_string()
            ])
            .as_deref(),
            Some("Weekly on Mon, Wed, Fri, until Dec 31, 2026")
        );
    }

    #[test]
    fn from_api_json_parses_html_links_rooms_rsvp_and_attachments() {
        let mut master_map = HashMap::new();
        master_map.insert(
            "series123".to_string(),
            vec!["RRULE:FREQ=WEEKLY".to_string()],
        );

        let payload = json!({
            "id": "series123_20260715T170000Z",
            "iCalUID": "uid-123@google.com",
            "status": "confirmed",
            "summary": "Design Sync",
            "description": "<p>Agenda:</p><ul><li>Review <a href=\"https://docs.google.com/document/d/abc/edit\">Design Doc</a></li><li>Check metrics</li></ul>",
            "location": "1600 Amphitheatre Pkwy, Mountain View, CA",
            "start": { "dateTime": "2026-07-15T10:00:00-07:00" },
            "end": { "dateTime": "2026-07-15T11:00:00-07:00" },
            "recurringEventId": "series123",
            "hangoutLink": "https://meet.google.com/abc-defg-hij",
            "organizer": { "email": "boss@example.com", "self": false },
            "attendees": [
                { "email": "me@example.com", "displayName": "Me", "self": true, "responseStatus": "needsAction" },
                { "email": "boss@example.com", "displayName": "Boss", "organizer": true, "responseStatus": "accepted" },
                { "email": "room-1@resource.calendar.google.com", "displayName": "Conf Room A", "resource": true, "responseStatus": "accepted" }
            ],
            "attachments": [
                { "title": "Slides", "fileUrl": "https://docs.google.com/presentation/d/xyz/edit" }
            ]
        });

        let ev = CalendarEvent::from_api_json(&payload, &master_map).expect("valid event");
        assert_eq!(ev.summary, "Design Sync");
        assert_eq!(ev.ical_uid.as_deref(), Some("uid-123@google.com"));
        assert!(ev.is_recurring());
        assert_eq!(ev.recurring_series_key(), "series123");
        assert_eq!(ev.recurrence_rules, vec!["RRULE:FREQ=WEEKLY"]);
        assert!(ev.needs_rsvp());
        assert_eq!(ev.attendees.len(), 2);
        assert_eq!(ev.conference_rooms, vec!["Conf Room A"]);
        assert_eq!(
            ev.short_meet_label().as_deref(),
            Some("meet.google.com/abc-defg-hij")
        );

        let atts = ev.all_attachments();
        assert_eq!(atts.len(), 2);
        assert_eq!(atts[0].title, "Slides");
        assert_eq!(atts[1].title, "Design Doc");

        let (loc, maps_url) = ev.primary_location_maps_link().expect("maps link");
        assert_eq!(loc, "1600 Amphitheatre Pkwy, Mountain View, CA");
        assert!(maps_url.starts_with("https://www.google.com/maps/search/?api=1&query="));

        // Cancelled event is dropped
        let cancelled = json!({ "id": "x", "status": "cancelled" });
        assert!(CalendarEvent::from_api_json(&cancelled, &master_map).is_none());
    }

    #[test]
    fn conflicts_and_upcoming_countdown() {
        let _tz_lock = tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let date = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let make_ev = |id: &str, start: &str, end: &str, rsvp: RsvpStatus| CalendarEvent {
            id: id.to_string(),
            ical_uid: None,
            summary: id.to_string(),
            description: None,
            location: None,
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
            self_rsvp: rsvp,
            is_organizer: true,
            organizer_email: None,
            attendees: Vec::new(),
            conference_rooms: Vec::new(),
            conference_room_emails: Vec::new(),
            attachments: Vec::new(),
            html_links: Vec::new(),
            color_id: None,
            visibility: None,
            guests_can_modify: false,
            transparency: None,
        };

        let events = vec![
            make_ev(
                "a",
                "2026-07-15T10:00:00-07:00",
                "2026-07-15T11:00:00-07:00",
                RsvpStatus::Accepted,
            ),
            make_ev(
                "b",
                "2026-07-15T10:30:00-07:00",
                "2026-07-15T11:30:00-07:00",
                RsvpStatus::Accepted,
            ),
            make_ev(
                "c",
                "2026-07-15T10:30:00-07:00",
                "2026-07-15T11:00:00-07:00",
                RsvpStatus::Declined,
            ),
            make_ev(
                "d",
                "2026-07-15T13:00:00-07:00",
                "2026-07-15T14:00:00-07:00",
                RsvpStatus::Accepted,
            ),
        ];

        let conflicts = compute_conflicting_ids(&events, date);
        assert!(conflicts.contains("a"));
        assert!(conflicts.contains("b"));
        assert!(!conflicts.contains("c")); // declined excluded
        assert!(!conflicts.contains("d"));

        let now = DateTime::parse_from_rfc3339("2026-07-15T09:45:00-07:00")
            .unwrap()
            .with_timezone(&chrono_tz::America::Los_Angeles);
        let (next_ev, mins) = upcoming_meeting_countdown_minutes(&events, now).unwrap();
        assert_eq!(next_ev.id, "a");
        assert_eq!(mins, 15);
    }

    #[test]
    fn event_form_draft_round_trip_regular_recurring_ooo_and_dirty_tracking() {
        let _tz_lock = tz_test_guard();
        let tz = chrono_tz::America::Los_Angeles;
        set_active_tz(tz);

        let d = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let mut draft = EventFormDraft::new_for_date(d, true);
        assert!(!draft.is_dirty());
        draft.title = "Weekly Sync".to_string();
        draft.start_time_str = "10:00".to_string();
        draft.end_time_str = "11:00".to_string();
        draft.attendees_str = "alice@example.com, bob@example.com".to_string();
        draft.location = "Room 101".to_string();
        draft.description = "Agenda:\n- Updates".to_string();
        assert!(draft.is_dirty());

        let (s_rfc, e_rfc) = draft.to_local_rfc3339_pair(tz).unwrap();
        assert!(s_rfc.contains("2026-07-15T10:00:00-07:00"));
        assert!(e_rfc.contains("2026-07-15T11:00:00-07:00"));

        // Markdown round-trip (regular recurring)
        let md = draft.to_markdown();
        let mut parsed = EventFormDraft::new_for_date(d, false);
        parsed.apply_markdown(&md).unwrap();
        assert_eq!(parsed.title, "Weekly Sync");
        assert!(!parsed.is_ooo);
        assert_eq!(parsed.start_time_str, "10:00");
        assert_eq!(parsed.end_time_str, "11:00");
        assert_eq!(parsed.attendees_str, "alice@example.com, bob@example.com");
        assert_eq!(parsed.location, "Room 101");
        assert_eq!(parsed.description, "Agenda:\n- Updates");
        assert!(parsed.effective_rrule().is_some());

        // Toggle OOO & Markdown round-trip (OOO)
        let mut ooo = EventFormDraft::new_ooo_for_date(d);
        ooo.end_date_str = "2026-07-17".to_string();
        ooo.ooo_decline_mode = OooDeclineMode::OnlyNew;
        ooo.ooo_decline_message = "On vacation".to_string();
        let ooo_md = ooo.to_markdown();

        let mut ooo_parsed = EventFormDraft::new_for_date(d, false);
        ooo_parsed.apply_markdown(&ooo_md).unwrap();
        assert!(ooo_parsed.is_ooo);
        assert_eq!(ooo_parsed.title, "Out of Office");
        assert_eq!(ooo_parsed.start_time_str, "00:00");
        assert_eq!(ooo_parsed.end_time_str, "24:00");
        assert_eq!(ooo_parsed.end_date_str, "2026-07-17");
        let (s_rfc, e_rfc) = ooo_parsed
            .to_local_rfc3339_pair(chrono_tz::America::Los_Angeles)
            .unwrap();
        assert_eq!(s_rfc, "2026-07-15T00:00:00-07:00");
        assert_eq!(e_rfc, "2026-07-18T00:00:00-07:00");
        assert!(ooo_parsed.ooo_auto_decline);
        assert_eq!(ooo_parsed.ooo_decline_mode, OooDeclineMode::OnlyNew);
        assert_eq!(ooo_parsed.ooo_decline_message, "On vacation");

        ooo_parsed.toggle_ooo();
        assert!(!ooo_parsed.is_ooo);
        assert!(ooo_parsed.title.is_empty());

        // from_event preserves recurring rules & attendees
        let ev = CalendarEvent {
            id: "ev1".to_string(),
            ical_uid: None,
            summary: "Planning".to_string(),
            description: Some("Sprint notes".to_string()),
            location: Some("HQ".to_string()),
            start_rfc3339: Some("2026-07-15T14:00:00-07:00".to_string()),
            end_rfc3339: Some("2026-07-15T15:00:00-07:00".to_string()),
            start_date: None,
            end_date: None,
            all_day: false,
            event_type: "default".to_string(),
            work_location: None,
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: Some("master1".to_string()),
            recurrence_rules: vec!["RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE".to_string()],
            hangout_link: Some("https://meet.google.com/abc-defg-hij".to_string()),
            html_link: None,
            self_rsvp: RsvpStatus::Accepted,
            is_organizer: true,
            organizer_email: None,
            attendees: vec![
                Attendee {
                    email: "me@example.com".to_string(),
                    display_name: None,
                    response_status: RsvpStatus::Accepted,
                    is_self: true,
                    is_organizer: true,
                    optional: false,
                    comment: None,
                },
                Attendee {
                    email: "bob@example.com".to_string(),
                    display_name: None,
                    response_status: RsvpStatus::NeedsAction,
                    is_self: false,
                    is_organizer: false,
                    optional: false,
                    comment: None,
                },
            ],
            conference_rooms: Vec::new(),
            conference_room_emails: Vec::new(),
            attachments: Vec::new(),
            html_links: Vec::new(),
            color_id: None,
            visibility: None,
            guests_can_modify: true,
            transparency: None,
        };
        let from_ev = EventFormDraft::from_event(&ev, true);
        assert!(!from_ev.is_dirty());
        assert_eq!(from_ev.title, "Planning");
        assert_eq!(from_ev.attendees_str, "bob@example.com");
        assert_eq!(from_ev.recurrence_preset, RecurrencePreset::Biweekly);
        assert!(from_ev.by_days[0] && from_ev.by_days[2]);
        assert!(from_ev.attach_gvc);
    }
}
