//! 3-tier meeting start notification state machine and mux/terminal badge controller.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chrono::DateTime;
use chrono_tz::Tz;
use dash_ui::terminal::{set_notify_priority, set_pin_badge, set_tab_name};

use crate::models::{upcoming_meeting_countdown_minutes, CalendarEvent};

const ALERT_AUTO_EXPIRY_SECS: u64 = 300;
const SNOOZE_DURATION_SECS: u64 = 300;

/// Deduplicating terminal / kitty-mux / tmux badge controller.
#[derive(Debug, Default)]
pub struct TerminalBadgeController {
    last_emitted: Option<(String, String, bool)>,
}

impl TerminalBadgeController {
    /// Compute the desired `(tab_name, pin_badge, high_priority)` triple from alert & countdown state.
    pub fn compute_badge_state(
        active_alert: bool,
        countdown_mins: Option<i64>,
    ) -> (String, String, bool) {
        if active_alert {
            ("cal·now".to_string(), "now".to_string(), true)
        } else if let Some(m) = countdown_mins {
            if (1..=30).contains(&m) {
                (format!("cal·{m}m"), format!("{m}m"), false)
            } else {
                ("cal".to_string(), String::new(), false)
            }
        } else {
            ("cal".to_string(), String::new(), false)
        }
    }

    /// Emit terminal / mux badge updates only when state actually changes.
    pub fn sync_badges(&mut self, active_alert: bool, countdown_mins: Option<i64>) {
        let next = Self::compute_badge_state(active_alert, countdown_mins);
        if self.last_emitted.as_ref() == Some(&next) {
            return;
        }
        let (ref tab_name, ref pin_badge, high) = next;
        if !cfg!(test) {
            let mut stdout = io::stdout();
            let _ = set_tab_name(&mut stdout, tab_name);
            let _ = set_pin_badge(&mut stdout, pin_badge);
            let _ = set_notify_priority(&mut stdout, if high { "high" } else { "" });

            if std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()) {
                tmux_set_badge_async(pin_badge);
            }
        }
        self.last_emitted = Some(next);
    }

    /// Ring the terminal bell (`\x07`) on high-priority T-0m meeting alerts.
    pub fn ring_bell() {
        if cfg!(test) {
            return;
        }
        let mut stdout = io::stdout();
        let _ = stdout.write_all(b"\x07");
        let _ = stdout.flush();
    }
}

fn tmux_set_badge_async(badge: &str) {
    let val = badge.to_string();
    let _ = thread::Builder::new()
        .name("tmux-cal-badge".to_string())
        .spawn(move || {
            let _ = Command::new("tmux")
                .args(["set-option", "-w", "@cal_badge", &val])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
}

/// Output produced by [`NotificationState::check`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NotificationTickOutcome {
    pub countdown_mins: Option<i64>,
    pub trigger_modal_event_id: Option<String>,
    pub should_ring_bell: bool,
    pub active_alert: bool,
}

/// 3-tier meeting start notification state machine:
/// - Tier 1: Countdown badge (`<= 30m`)
/// - Tier 2: Top alert banner (`T-5m..T+5m`)
/// - Tier 3: `T-0m` `MeetingStartAlert` modal + bell (with snooze expiry & 5m auto-expiry)
#[derive(Debug, Clone, Default)]
pub struct NotificationState {
    pub dismissed_banner_ids: HashSet<String>,
    pub notified_modal_ids: HashSet<String>,
    pub snoozed_until: HashMap<String, Instant>,
    pub active_alert_event_id: Option<String>,
    pub alert_triggered_at: Option<Instant>,
}

impl NotificationState {
    /// Evaluate all 3 notification tiers at `(now_tz, now_inst)`.
    pub fn check(
        &mut self,
        events: &[CalendarEvent],
        now_tz: DateTime<Tz>,
        now_inst: Instant,
        modal_is_none: bool,
    ) -> NotificationTickOutcome {
        // 1. Auto-expire active alert after 5 minutes or if event was removed/declined/dismissed/snoozed
        if let Some(ref active_id) = self.active_alert_event_id {
            let expired_by_age = self.alert_triggered_at.is_some_and(|t| {
                now_inst.saturating_duration_since(t) >= Duration::from_secs(ALERT_AUTO_EXPIRY_SECS)
            });
            let still_eligible = events
                .iter()
                .find(|e| e.id == *active_id)
                .is_some_and(CalendarEvent::is_meeting_notification_eligible);
            let suppressed = self.dismissed_banner_ids.contains(active_id)
                || self
                    .snoozed_until
                    .get(active_id)
                    .is_some_and(|&until| now_inst < until);
            if expired_by_age || !still_eligible || suppressed {
                self.active_alert_event_id = None;
                self.alert_triggered_at = None;
            }
        }

        // 2. Expire snoozes where `now_inst >= until` (removing from both snoozed_until & notified_modal_ids)
        let expired_snooze_ids: HashSet<String> = self
            .snoozed_until
            .iter()
            .filter_map(|(id, &until)| {
                if now_inst >= until {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        for id in &expired_snooze_ids {
            self.snoozed_until.remove(id);
            self.notified_modal_ids.remove(id);
            self.dismissed_banner_ids.remove(id);
        }

        // 3. Tier 1: Countdown badge (<= 30m)
        let countdown_mins =
            upcoming_meeting_countdown_minutes(events, now_tz).map(|(_, mins)| mins);

        // 4. Tier 3: T-0m modal trigger (or snooze re-trigger)
        let today = now_tz.date_naive();
        let mut trigger_modal_event_id: Option<String> = None;
        let mut should_ring_bell = false;

        for ev in events {
            if !ev.is_meeting_notification_eligible() {
                continue;
            }
            if self.notified_modal_ids.contains(&ev.id) {
                continue;
            }
            if self
                .snoozed_until
                .get(&ev.id)
                .is_some_and(|&until| now_inst < until)
            {
                continue;
            }
            let Some(start) = ev.start_local() else {
                continue;
            };
            if start.date_naive() != today {
                continue;
            }
            let diff_secs = (start - now_tz).num_seconds();
            let normal_t0 = (-60..=0).contains(&diff_secs);
            let snooze_retrigger =
                expired_snooze_ids.contains(&ev.id) && (-900..=60).contains(&diff_secs);
            if normal_t0 || snooze_retrigger {
                self.notified_modal_ids.insert(ev.id.clone());
                self.active_alert_event_id = Some(ev.id.clone());
                self.alert_triggered_at = Some(now_inst);
                should_ring_bell = true;
                if modal_is_none {
                    trigger_modal_event_id = Some(ev.id.clone());
                }
                break;
            }
        }

        NotificationTickOutcome {
            countdown_mins,
            trigger_modal_event_id,
            should_ring_bell,
            active_alert: self.active_alert_event_id.is_some(),
        }
    }

    /// Tier 2: Return the first eligible today event in `T-5m..T+5m` (`-300 <= diff_secs <= 300`),
    /// skipping dismissed and actively snoozed events.
    pub fn active_starting_banner_event<'a>(
        &self,
        events: &'a [CalendarEvent],
        now_tz: DateTime<Tz>,
        now_inst: Instant,
    ) -> Option<(&'a CalendarEvent, i64)> {
        let today = now_tz.date_naive();
        let mut candidates: Vec<(&CalendarEvent, i64)> = Vec::new();
        for ev in events {
            if !ev.is_meeting_notification_eligible() {
                continue;
            }
            if self.dismissed_banner_ids.contains(&ev.id) {
                continue;
            }
            if self
                .snoozed_until
                .get(&ev.id)
                .is_some_and(|&until| now_inst < until)
            {
                continue;
            }
            let Some(start) = ev.start_local() else {
                continue;
            };
            if start.date_naive() != today {
                continue;
            }
            let diff_secs = (start - now_tz).num_seconds();
            if (-300..=300).contains(&diff_secs) {
                candidates.push((ev, diff_secs));
            }
        }
        candidates.sort_by_key(|(_, diff)| diff.abs());
        candidates.into_iter().next()
    }

    /// Format the top alert banner text (`STARTING IN Nm:` / `STARTING NOW:` / `STARTED Nm AGO:`).
    pub fn format_banner_text(ev: &CalendarEvent, diff_secs: i64) -> String {
        let prefix = if diff_secs > 30 {
            let mins = (diff_secs + 30) / 60;
            format!("STARTING IN {mins}m:")
        } else if diff_secs >= -30 {
            "STARTING NOW:".to_string()
        } else {
            let mins = (-diff_secs + 30) / 60;
            format!("STARTED {mins}m AGO:")
        };
        format!(
            "{prefix} {}  ·  [J] Join Meet  [s] Snooze 5m  [x] Dismiss",
            ev.summary
        )
    }

    /// Snooze an event alert/banner for 5 minutes.
    pub fn snooze_5m(&mut self, event_id: &str, now_inst: Instant) {
        self.snoozed_until.insert(
            event_id.to_string(),
            now_inst + Duration::from_secs(SNOOZE_DURATION_SECS),
        );
        if self.active_alert_event_id.as_deref() == Some(event_id) {
            self.clear_active_alert();
        }
    }

    /// Permanently dismiss banner and T-0m modal notifications for `event_id`.
    pub fn dismiss(&mut self, event_id: &str) {
        self.dismissed_banner_ids.insert(event_id.to_string());
        self.notified_modal_ids.insert(event_id.to_string());
        self.snoozed_until.remove(event_id);
        if self.active_alert_event_id.as_deref() == Some(event_id) {
            self.clear_active_alert();
        }
    }

    /// Manually trigger a high-priority alert (e.g. `N` keybinding).
    pub fn trigger_manual(&mut self, event_id: String, now_inst: Instant) {
        self.active_alert_event_id = Some(event_id);
        self.alert_triggered_at = Some(now_inst);
    }

    /// Clear high-priority active alert state (called on any keypress or `FocusGained`).
    pub fn clear_active_alert(&mut self) {
        self.active_alert_event_id = None;
        self.alert_triggered_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{set_active_tz, RsvpStatus};
    use chrono::Duration as ChronoDuration;

    fn make_event(
        id: &str,
        start: DateTime<Tz>,
        event_type: &str,
        all_day: bool,
        rsvp: RsvpStatus,
    ) -> CalendarEvent {
        let end = start + ChronoDuration::minutes(30);
        CalendarEvent {
            id: id.to_string(),
            ical_uid: None,
            summary: format!("Event {id}"),
            description: None,
            location: None,
            start_rfc3339: if all_day {
                None
            } else {
                Some(start.to_rfc3339())
            },
            end_rfc3339: if all_day {
                None
            } else {
                Some(end.to_rfc3339())
            },
            start_date: if all_day {
                Some(start.date_naive())
            } else {
                None
            },
            end_date: if all_day {
                Some(start.date_naive() + ChronoDuration::days(1))
            } else {
                None
            },
            all_day,
            event_type: event_type.to_string(),
            work_location: None,
            ooo_decline_mode: None,
            ooo_decline_message: None,
            recurring_event_id: None,
            recurrence_rules: Vec::new(),
            hangout_link: Some("https://meet.google.com/abc-defg-hij".to_string()),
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
        }
    }

    #[test]
    fn badge_controller_formats_now_countdown_and_idle() {
        assert_eq!(
            TerminalBadgeController::compute_badge_state(true, Some(5)),
            ("cal·now".to_string(), "now".to_string(), true)
        );
        assert_eq!(
            TerminalBadgeController::compute_badge_state(false, Some(12)),
            ("cal·12m".to_string(), "12m".to_string(), false)
        );
        assert_eq!(
            TerminalBadgeController::compute_badge_state(false, Some(31)),
            ("cal".to_string(), String::new(), false)
        );
        assert_eq!(
            TerminalBadgeController::compute_badge_state(false, None),
            ("cal".to_string(), String::new(), false)
        );
    }

    #[test]
    fn notification_state_machine_covers_tiers_snooze_clear_expiry_and_exclusions() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let base_tz = DateTime::parse_from_rfc3339("2026-07-15T10:00:00-07:00")
            .unwrap()
            .with_timezone(&chrono_tz::America::Los_Angeles);
        let t0 = Instant::now();

        // Excluded events (declined, OOO, all-day) must never trigger notifications
        let declined = make_event("dec", base_tz, "default", false, RsvpStatus::Declined);
        let ooo = make_event("ooo", base_tz, "outOfOffice", false, RsvpStatus::Accepted);
        let allday = make_event("ad", base_tz, "default", true, RsvpStatus::Accepted);
        let excluded = vec![declined, ooo, allday];

        let mut ns = NotificationState::default();
        let out_ex = ns.check(&excluded, base_tz, t0, true);
        assert_eq!(out_ex.countdown_mins, None);
        assert_eq!(out_ex.trigger_modal_event_id, None);
        assert!(!out_ex.should_ring_bell);
        assert!(ns
            .active_starting_banner_event(&excluded, base_tz, t0)
            .is_none());

        // Eligible event starting at 10:00
        let meeting = make_event("m1", base_tz, "default", false, RsvpStatus::Accepted);
        let events = vec![meeting];

        // T-20m: badge countdown only, no banner, no modal
        let at_t_minus_20 = base_tz - ChronoDuration::minutes(20);
        let out_20 = ns.check(&events, at_t_minus_20, t0, true);
        assert_eq!(out_20.countdown_mins, Some(20));
        assert_eq!(out_20.trigger_modal_event_id, None);
        assert!(ns
            .active_starting_banner_event(&events, at_t_minus_20, t0)
            .is_none());

        // T-4m: banner active, no modal yet
        let at_t_minus_4 = base_tz - ChronoDuration::minutes(4);
        let out_4 = ns.check(&events, at_t_minus_4, t0, true);
        assert_eq!(out_4.trigger_modal_event_id, None);
        let (banner_ev, diff) = ns
            .active_starting_banner_event(&events, at_t_minus_4, t0)
            .expect("banner should appear at T-4m");
        assert_eq!(banner_ev.id, "m1");
        assert_eq!(diff, 240);
        assert!(
            NotificationState::format_banner_text(banner_ev, diff).starts_with("STARTING IN 4m:")
        );

        // T-0m: triggers modal + bell + active alert
        let out_0 = ns.check(&events, base_tz, t0, true);
        assert_eq!(out_0.trigger_modal_event_id.as_deref(), Some("m1"));
        assert!(out_0.should_ring_bell);
        assert!(out_0.active_alert);

        // Keypress / FocusGained clears active alert
        ns.clear_active_alert();
        assert!(ns.active_alert_event_id.is_none());

        // Snooze for 5m suppresses banner and re-triggers modal when snooze expires
        ns.snooze_5m("m1", t0);
        assert!(ns
            .active_starting_banner_event(&events, base_tz, t0 + Duration::from_secs(60))
            .is_none());

        let t_snooze_done = t0 + Duration::from_secs(301);
        let at_t_plus_5 = base_tz + ChronoDuration::minutes(5);
        let out_retrigger = ns.check(&events, at_t_plus_5, t_snooze_done, true);
        assert_eq!(out_retrigger.trigger_modal_event_id.as_deref(), Some("m1"));
        assert!(out_retrigger.should_ring_bell);
        assert!(out_retrigger.active_alert);

        // 5-minute auto-expiry clears active alert
        let t_expired = t_snooze_done + Duration::from_secs(301);
        let out_exp = ns.check(
            &events,
            at_t_plus_5 + ChronoDuration::minutes(5),
            t_expired,
            true,
        );
        assert!(!out_exp.active_alert);
    }
}
