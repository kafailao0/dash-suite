//! Move / Find-Time scheduling engine (`f` interactive Move Mode) and `/freeBusy` interval math.

use std::collections::HashSet;

use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveTime, TimeZone, Timelike, Utc,
};
use chrono_tz::Tz;

use crate::models::{CalendarEvent, RsvpStatus, WorkingHoursSchedule};

pub const DEFAULT_WORK_START_MINS: u32 = 540; // 09:00
pub const DEFAULT_WORK_END_MINS: u32 = 1080; // 18:00
pub const DAY_DISTANCE_WEIGHT_MINS: u32 = 120;
pub const OFF_HOURS_MARGIN_MINS: u32 = 120;
pub const SLOT_STEP_MINS: u32 = 30;

/// Half-open UTC busy interval `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyInterval {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// Aggregated `/freeBusy` data for one canonical week window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FreeBusyWeekData {
    pub attendee_busy: Vec<BusyInterval>,
    pub unavailable_count: usize,
    pub checked_attendees: usize,
}

/// Candidate slot produced by [`compute_candidate_slots`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateSlot {
    pub date: NaiveDate,
    pub start_mins: u32,
    pub end_mins: u32,
    pub start_dt: DateTime<Utc>,
    pub end_dt: DateTime<Utc>,
    pub shortcut: Option<u8>,
    pub score: u32,
}

/// Return `Ok(())` when `ev` can be moved interactively, or `Err(reason)` explaining why not.
pub fn can_move_event(ev: &CalendarEvent) -> Result<(), &'static str> {
    if ev.is_all_day_banner() {
        return Err(
            "Cannot interactively move all-day or multi-day banner events (use `e` to edit)",
        );
    }
    if ev.start_local().is_none() || ev.end_local().is_none() {
        return Err("Event is missing start or end timestamp");
    }
    if !ev.is_organizer && !ev.guests_can_modify {
        return Err("Only the organizer (or guests with modify permission) can move this event");
    }
    Ok(())
}

fn is_resource_or_group_email(email: &str) -> bool {
    let lower = email.trim().to_ascii_lowercase();
    lower.ends_with("@resource.calendar.google.com")
        || lower.ends_with("@group.calendar.google.com")
}

/// Collect emails of required non-self human attendees to check in `/freeBusy`.
///
/// - Excludes self, optional attendees, and room resources.
/// - **Keeps declined required attendees** (so rescheduling finds a time they can actually make).
/// - Includes non-self organizer if user is a guest with `guestsCanModify`.
pub fn required_other_attendee_emails(ev: &CalendarEvent, user_email: Option<&str>) -> Vec<String> {
    let self_lower = user_email.map(|s| s.trim().to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();

    for att in &ev.attendees {
        let email = att.email.trim();
        if email.is_empty() || att.is_self || att.optional || is_resource_or_group_email(email) {
            continue;
        }
        let lower = email.to_ascii_lowercase();
        if self_lower.as_deref() == Some(lower.as_str()) {
            continue;
        }
        if seen.insert(lower) {
            out.push(email.to_string());
        }
    }

    if !ev.is_organizer {
        if let Some(org) = ev.organizer_email.as_deref().map(str::trim) {
            if !org.is_empty() && !is_resource_or_group_email(org) {
                let lower = org.to_ascii_lowercase();
                if self_lower.as_deref() != Some(lower.as_str()) && seen.insert(lower) {
                    out.push(org.to_string());
                }
            }
        }
    }

    out
}

/// Count all unique non-self, non-resource human attendees (including optional & non-self organizer).
pub fn other_human_attendee_count(ev: &CalendarEvent, user_email: Option<&str>) -> usize {
    let self_lower = user_email.map(|s| s.trim().to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();

    for att in &ev.attendees {
        let email = att.email.trim();
        if email.is_empty() || att.is_self || is_resource_or_group_email(email) {
            continue;
        }
        let lower = email.to_ascii_lowercase();
        if self_lower.as_deref() != Some(lower.as_str()) {
            seen.insert(lower);
        }
    }

    if !ev.is_organizer {
        if let Some(org) = ev.organizer_email.as_deref().map(str::trim) {
            if !org.is_empty() && !is_resource_or_group_email(org) {
                let lower = org.to_ascii_lowercase();
                if self_lower.as_deref() != Some(lower.as_str()) {
                    seen.insert(lower);
                }
            }
        }
    }

    seen.len()
}

/// Extract merged UTC busy intervals from the user's own cached events.
///
/// Skips `exclude_event_id`, `workingLocation`, `Declined`, and `transparency == "transparent"`.
pub fn local_busy_intervals(
    events: &[CalendarEvent],
    exclude_event_id: &str,
    tz: Tz,
) -> Vec<BusyInterval> {
    let mut raw = Vec::new();
    for ev in events {
        if ev.id == exclude_event_id
            || ev.event_type == "workingLocation"
            || ev.self_rsvp == RsvpStatus::Declined
            || ev.transparency.as_deref() == Some("transparent")
        {
            continue;
        }
        if ev.all_day {
            // Only opaque all-day events (e.g. OOO) block time
            if ev.event_type == "outOfOffice" || ev.transparency.as_deref() == Some("opaque") {
                if let Some(sd) = ev.start_date {
                    let ed = ev.end_date.unwrap_or_else(|| sd + Duration::days(1));
                    let s_utc = local_slot_utc(sd, 0, tz);
                    let e_utc = local_slot_utc(ed, 0, tz);
                    if e_utc > s_utc {
                        raw.push(BusyInterval {
                            start: s_utc,
                            end: e_utc,
                        });
                    }
                }
            }
            continue;
        }
        let (Some(s_str), Some(e_str)) = (ev.start_rfc3339.as_deref(), ev.end_rfc3339.as_deref())
        else {
            continue;
        };
        if let (Ok(s), Ok(e)) = (
            DateTime::parse_from_rfc3339(s_str),
            DateTime::parse_from_rfc3339(e_str),
        ) {
            let su = s.with_timezone(&Utc);
            let eu = e.with_timezone(&Utc);
            if eu > su {
                raw.push(BusyInterval { start: su, end: eu });
            }
        }
    }
    merge_busy_intervals(raw)
}

/// Sort and coalesce overlapping or adjacent busy intervals.
pub fn merge_busy_intervals(mut intervals: Vec<BusyInterval>) -> Vec<BusyInterval> {
    intervals.retain(|iv| iv.end > iv.start);
    if intervals.is_empty() {
        return intervals;
    }
    intervals.sort_by_key(|iv| (iv.start, iv.end));
    let mut merged: Vec<BusyInterval> = Vec::with_capacity(intervals.len());
    for iv in intervals {
        if let Some(last) = merged.last_mut() {
            if iv.start <= last.end {
                if iv.end > last.end {
                    last.end = iv.end;
                }
                continue;
            }
        }
        merged.push(iv);
    }
    merged
}

/// Subtract `[cut_start, cut_end)` from `intervals` so partial shifts of the moving event
/// do not collide with the event's own current time slot on attendees' calendars.
pub fn subtract_interval(
    intervals: &[BusyInterval],
    cut_start: DateTime<Utc>,
    cut_end: DateTime<Utc>,
) -> Vec<BusyInterval> {
    if cut_end <= cut_start {
        return intervals.to_vec();
    }
    let mut out = Vec::with_capacity(intervals.len());
    for iv in intervals {
        if iv.end <= cut_start || iv.start >= cut_end {
            out.push(iv.clone());
        } else {
            if iv.start < cut_start {
                out.push(BusyInterval {
                    start: iv.start,
                    end: cut_start,
                });
            }
            if iv.end > cut_end {
                out.push(BusyInterval {
                    start: cut_end,
                    end: iv.end,
                });
            }
        }
    }
    merge_busy_intervals(out)
}

fn local_slot_utc(date: NaiveDate, mins_from_midnight: u32, tz: Tz) -> DateTime<Utc> {
    let extra_days = i64::from(mins_from_midnight / 1440);
    let rem = mins_from_midnight % 1440;
    let d = date + Duration::days(extra_days);
    let t = NaiveTime::from_hms_opt(rem / 60, rem % 60, 0).unwrap_or(NaiveTime::MIN);
    let ndt = d.and_time(t);
    match tz.from_local_datetime(&ndt) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.with_timezone(&Utc),
        LocalResult::None => {
            let shifted = ndt + Duration::hours(1);
            match tz.from_local_datetime(&shifted) {
                LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.with_timezone(&Utc),
                LocalResult::None => Utc.from_utc_datetime(&ndt),
            }
        }
    }
}

fn overlaps_any(busy: &[BusyInterval], start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
    busy.iter().any(|iv| iv.start < end && start < iv.end)
}

/// Parameters for [`compute_candidate_slots`].
pub struct SlotSearchParams<'a> {
    pub visible_days: &'a [NaiveDate],
    pub orig_start_utc: DateTime<Utc>,
    pub orig_end_utc: DateTime<Utc>,
    pub now_utc: DateTime<Utc>,
    pub tz: Tz,
    pub working_hours: &'a WorkingHoursSchedule,
    pub local_busy: &'a [BusyInterval],
    pub attendee_busy: &'a [BusyInterval],
    pub ignore_guests: bool,
    pub all_grid_hours: bool,
    pub visible_grid_start_mins: u32,
    pub visible_grid_end_mins: u32,
}

/// Compute ranked candidate slots across `visible_days`, assigning shortcuts `1..=9` to the top 9
/// closest slots and returning all slots sorted chronologically.
pub fn compute_candidate_slots(params: &SlotSearchParams<'_>) -> Vec<CandidateSlot> {
    let duration_secs = (params.orig_end_utc - params.orig_start_utc).num_seconds();
    if duration_secs <= 0 || params.visible_days.is_empty() {
        return Vec::new();
    }
    let duration = Duration::seconds(duration_secs);
    let duration_mins = ((duration_secs + 59) / 60) as u32;

    let orig_local = params.orig_start_utc.with_timezone(&params.tz);
    let orig_date = orig_local.date_naive();
    let orig_start_mins = orig_local.hour() * 60 + orig_local.minute();
    let orig_end_mins = orig_start_mins.saturating_add(duration_mins);

    // Combine busy intervals (subtracting the moving event's current time slot from attendee busy)
    let mut combined_busy = params.local_busy.to_vec();
    if !params.ignore_guests && !params.attendee_busy.is_empty() {
        let adjusted = subtract_interval(
            params.attendee_busy,
            params.orig_start_utc,
            params.orig_end_utc,
        );
        combined_busy.extend(adjusted);
    }
    let combined_busy = merge_busy_intervals(combined_busy);

    // Anchor date inside visible_days for proximity scoring
    let anchor_date = if params.visible_days.contains(&orig_date) {
        orig_date
    } else if orig_date < params.visible_days[0] {
        params.visible_days[0]
    } else {
        *params.visible_days.last().unwrap()
    };

    let mut slots: Vec<CandidateSlot> = Vec::new();

    for &date in params.visible_days {
        let windows: Vec<(u32, u32)> = if params.all_grid_hours {
            let lo = params.visible_grid_start_mins.min(1440);
            let hi = params.visible_grid_end_mins.clamp(lo, 1440);
            if hi > lo {
                vec![(lo, hi)]
            } else {
                vec![(0, 1440)]
            }
        } else {
            let base = if params.working_hours.enabled {
                params.working_hours.windows_for_weekday(date.weekday())
            } else {
                vec![(DEFAULT_WORK_START_MINS, DEFAULT_WORK_END_MINS)]
            };
            let mut expanded = base;
            // Off-hours auto-expansion: if original event falls outside working hours,
            // expand window by ±120m around original event's time on every visible day.
            let orig_inside = expanded
                .iter()
                .any(|&(ws, we)| orig_start_mins >= ws && orig_end_mins <= we);
            if !orig_inside {
                let ext_start = orig_start_mins.saturating_sub(OFF_HOURS_MARGIN_MINS);
                let ext_end = (orig_end_mins + OFF_HOURS_MARGIN_MINS).min(1440);
                if ext_end > ext_start {
                    expanded.push((ext_start, ext_end));
                }
            }
            merge_minute_windows(expanded)
        };

        for (win_start, win_end) in windows {
            // Align to SLOT_STEP_MINS (:00 / :30)
            let mut m = win_start.div_ceil(SLOT_STEP_MINS) * SLOT_STEP_MINS;
            while m + duration_mins <= win_end {
                let start_dt = local_slot_utc(date, m, params.tz);
                let end_dt = start_dt + duration;

                if start_dt >= params.now_utc
                    && start_dt != params.orig_start_utc
                    && !overlaps_any(&combined_busy, start_dt, end_dt)
                {
                    let day_diff = (date - anchor_date).num_days().unsigned_abs() as u32;
                    let score = day_diff * DAY_DISTANCE_WEIGHT_MINS + m.abs_diff(orig_start_mins);
                    slots.push(CandidateSlot {
                        date,
                        start_mins: m,
                        end_mins: m + duration_mins,
                        start_dt,
                        end_dt,
                        shortcut: None,
                        score,
                    });
                }
                m += SLOT_STEP_MINS;
            }
        }
    }

    // Rank indices by (score ASC, earlier_penalty ASC, date ASC, start_mins ASC)
    // Preferring later over earlier when equidistant (`start_dt < orig_start_utc` gets penalty 1).
    let mut ranked_indices: Vec<usize> = (0..slots.len()).collect();
    ranked_indices.sort_by_key(|&i| {
        let s = &slots[i];
        let earlier_penalty: u8 = if s.start_dt < params.orig_start_utc {
            1
        } else {
            0
        };
        (s.score, earlier_penalty, s.date, s.start_mins)
    });

    for (rank, &idx) in ranked_indices.iter().take(9).enumerate() {
        slots[idx].shortcut = Some((rank + 1) as u8);
    }

    // Return all candidate slots sorted chronologically
    slots.sort_by_key(|s| (s.date, s.start_mins));
    slots
}

fn merge_minute_windows(mut wins: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    wins.retain(|&(s, e)| e > s);
    wins.sort_by_key(|&(s, e)| (s, e));
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (s, e) in wins {
        if let Some(last) = out.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        out.push((s, e));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{set_active_tz, Attendee};

    fn dt_utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn make_ev(id: &str, start: &str, end: &str) -> CalendarEvent {
        CalendarEvent {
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
            self_rsvp: RsvpStatus::Accepted,
            is_organizer: true,
            organizer_email: Some("me@example.com".to_string()),
            attendees: Vec::new(),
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
    fn merge_and_subtract_busy_intervals_work() {
        let merged = merge_busy_intervals(vec![
            BusyInterval {
                start: dt_utc("2026-07-15T17:00:00Z"),
                end: dt_utc("2026-07-15T18:00:00Z"),
            },
            BusyInterval {
                start: dt_utc("2026-07-15T17:30:00Z"),
                end: dt_utc("2026-07-15T19:00:00Z"),
            },
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].start, dt_utc("2026-07-15T17:00:00Z"));
        assert_eq!(merged[0].end, dt_utc("2026-07-15T19:00:00Z"));

        let sub = subtract_interval(
            &merged,
            dt_utc("2026-07-15T17:30:00Z"),
            dt_utc("2026-07-15T18:30:00Z"),
        );
        assert_eq!(sub.len(), 2);
        assert_eq!(sub[0].end, dt_utc("2026-07-15T17:30:00Z"));
        assert_eq!(sub[1].start, dt_utc("2026-07-15T18:30:00Z"));
    }

    #[test]
    fn required_attendees_keeps_declined_excludes_optional_and_counts_all_humans() {
        let mut ev = make_ev(
            "m",
            "2026-07-15T10:00:00-07:00",
            "2026-07-15T11:00:00-07:00",
        );
        ev.is_organizer = false;
        ev.guests_can_modify = true;
        ev.organizer_email = Some("org@example.com".to_string());
        ev.attendees = vec![
            Attendee {
                email: "me@example.com".to_string(),
                display_name: None,
                response_status: RsvpStatus::Accepted,
                is_self: true,
                is_organizer: false,
                optional: false,
                comment: None,
            },
            Attendee {
                email: "declined_req@example.com".to_string(),
                display_name: None,
                response_status: RsvpStatus::Declined,
                is_self: false,
                is_organizer: false,
                optional: false,
                comment: None,
            },
            Attendee {
                email: "opt@example.com".to_string(),
                display_name: None,
                response_status: RsvpStatus::Accepted,
                is_self: false,
                is_organizer: false,
                optional: true,
                comment: None,
            },
            Attendee {
                email: "room@resource.calendar.google.com".to_string(),
                display_name: Some("Room".to_string()),
                response_status: RsvpStatus::Accepted,
                is_self: false,
                is_organizer: false,
                optional: false,
                comment: None,
            },
        ];

        assert!(can_move_event(&ev).is_ok());
        let req = required_other_attendee_emails(&ev, Some("me@example.com"));
        assert_eq!(req, vec!["declined_req@example.com", "org@example.com"]);
        assert_eq!(other_human_attendee_count(&ev, Some("me@example.com")), 3);
    }

    #[test]
    fn compute_candidate_slots_scores_tiebreaks_later_expands_offhours_and_assigns_1_to_9() {
        let _tz_lock = crate::models::tz_test_guard();
        let tz = chrono_tz::America::Los_Angeles;
        set_active_tz(tz);

        let d1 = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
        let visible = vec![d1, d2];

        // Moving 11:00–12:00 on d1, now is 08:00 on d1
        let orig_start = dt_utc("2026-07-15T18:00:00Z"); // 11:00 PDT
        let orig_end = dt_utc("2026-07-15T19:00:00Z"); // 12:00 PDT
        let now = dt_utc("2026-07-15T15:00:00Z"); // 08:00 PDT

        // Attendee is busy at 11:00-12:00 (own slot -> subtracted!) and 13:00-14:00
        let attendee_busy = vec![
            BusyInterval {
                start: orig_start,
                end: orig_end,
            },
            BusyInterval {
                start: dt_utc("2026-07-15T20:00:00Z"), // 13:00 PDT
                end: dt_utc("2026-07-15T21:00:00Z"),   // 14:00 PDT
            },
        ];

        let slots = compute_candidate_slots(&SlotSearchParams {
            visible_days: &visible,
            orig_start_utc: orig_start,
            orig_end_utc: orig_end,
            now_utc: now,
            tz,
            working_hours: &WorkingHoursSchedule::default(),
            local_busy: &[],
            attendee_busy: &attendee_busy,
            ignore_guests: false,
            all_grid_hours: false,
            visible_grid_start_mins: 480,
            visible_grid_end_mins: 1200,
        });

        // Shortcut 1 should be 11:30 PDT (30m later, preferred over 10:30 PDT 30m earlier!)
        let s1 = slots.iter().find(|s| s.shortcut == Some(1)).unwrap();
        assert_eq!(s1.date, d1);
        assert_eq!(s1.start_mins, 11 * 60 + 30);

        let s2 = slots.iter().find(|s| s.shortcut == Some(2)).unwrap();
        assert_eq!(s2.date, d1);
        assert_eq!(s2.start_mins, 10 * 60 + 30);

        // 13:00 PDT is excluded because attendee is busy, unless ignore_guests is true
        assert!(!slots
            .iter()
            .any(|s| s.date == d1 && s.start_mins == 13 * 60));

        let slots_ign = compute_candidate_slots(&SlotSearchParams {
            visible_days: &visible,
            orig_start_utc: orig_start,
            orig_end_utc: orig_end,
            now_utc: now,
            tz,
            working_hours: &WorkingHoursSchedule::default(),
            local_busy: &[],
            attendee_busy: &attendee_busy,
            ignore_guests: true,
            all_grid_hours: false,
            visible_grid_start_mins: 480,
            visible_grid_end_mins: 1200,
        });
        assert!(slots_ign
            .iter()
            .any(|s| s.date == d1 && s.start_mins == 13 * 60));

        // Exactly 9 shortcuts assigned and output is sorted chronologically
        assert_eq!(slots.iter().filter(|s| s.shortcut.is_some()).count(), 9);
        assert!(slots
            .windows(2)
            .all(|w| (w[0].date, w[0].start_mins) <= (w[1].date, w[1].start_mins)));

        // Off-hours expansion: original event at 07:30-08:30 expands below 09:00
        let early_start = dt_utc("2026-07-15T14:30:00Z"); // 07:30 PDT
        let early_end = dt_utc("2026-07-15T15:30:00Z");
        let early_now = dt_utc("2026-07-15T12:00:00Z"); // 05:00 PDT
        let early_slots = compute_candidate_slots(&SlotSearchParams {
            visible_days: &[d1],
            orig_start_utc: early_start,
            orig_end_utc: early_end,
            now_utc: early_now,
            tz,
            working_hours: &WorkingHoursSchedule::default(),
            local_busy: &[],
            attendee_busy: &[],
            ignore_guests: false,
            all_grid_hours: false,
            visible_grid_start_mins: 0,
            visible_grid_end_mins: 1440,
        });
        assert!(early_slots.iter().any(|s| s.start_mins == 8 * 60));
    }
}
