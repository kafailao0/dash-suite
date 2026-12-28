#!/usr/bin/env python3
"""Generate 100% synthetic offline demo fixtures for cal-dash.

Writes isolated XDG cache/state files under the target directory:
  <root>/cache/cal-dash/cache.json
  <root>/data/cal-dash/state.json

All names, emails, meetings, and links are fictional (@example.com).
"""

from __future__ import annotations

import datetime as dt
import json
import os
import sys
from pathlib import Path
from zoneinfo import ZoneInfo

TZ_NAME = "America/Los_Angeles"
SECONDARY_TZ_NAME = "Asia/Tokyo"
USER_EMAIL = "alex.chen@example.com"


def rfc3339(day: dt.date, hour: int, minute: int, tz: ZoneInfo) -> str:
    return dt.datetime(day.year, day.month, day.day, hour, minute, tzinfo=tz).isoformat()


def make_attendee(
    email: str,
    name: str,
    status: str = "accepted",
    *,
    is_self: bool = False,
    is_organizer: bool = False,
    optional: bool = False,
    comment: str | None = None,
) -> dict:
    return {
        "email": email,
        "display_name": name,
        "response_status": status,
        "is_self": is_self,
        "is_organizer": is_organizer,
        "optional": optional,
        "comment": comment,
    }


def make_event(
    ev_id: str,
    summary: str,
    *,
    start_rfc3339: str | None = None,
    end_rfc3339: str | None = None,
    start_date: str | None = None,
    end_date: str | None = None,
    all_day: bool = False,
    event_type: str = "default",
    work_location: object = None,
    ooo_decline_mode: str | None = None,
    ooo_decline_message: str | None = None,
    recurring_event_id: str | None = None,
    recurrence_rules: list[str] | None = None,
    hangout_link: str | None = None,
    html_link: str | None = None,
    self_rsvp: str = "accepted",
    is_organizer: bool = False,
    organizer_email: str | None = None,
    attendees: list[dict] | None = None,
    conference_rooms: list[str] | None = None,
    attachments: list[dict] | None = None,
    location: str | None = None,
    description: str | None = None,
    transparency: str | None = None,
) -> dict:
    return {
        "id": ev_id,
        "ical_uid": f"{ev_id}@example.com",
        "summary": summary,
        "description": description,
        "location": location,
        "start_rfc3339": start_rfc3339,
        "end_rfc3339": end_rfc3339,
        "start_date": start_date,
        "end_date": end_date,
        "all_day": all_day,
        "event_type": event_type,
        "work_location": work_location,
        "ooo_decline_mode": ooo_decline_mode,
        "ooo_decline_message": ooo_decline_message,
        "recurring_event_id": recurring_event_id,
        "recurrence_rules": recurrence_rules or [],
        "hangout_link": hangout_link,
        "html_link": html_link
        or f"https://calendar.google.com/calendar/event?eid={ev_id}",
        "self_rsvp": self_rsvp,
        "is_organizer": is_organizer,
        "organizer_email": organizer_email or USER_EMAIL,
        "attendees": attendees or [],
        "conference_rooms": conference_rooms or [],
        "conference_room_emails": [],
        "attachments": attachments or [],
        "html_links": [],
        "color_id": None,
        "visibility": None,
        "guests_can_modify": is_organizer,
        "transparency": transparency,
    }


def build_year_summaries(year: int, mon: dt.date) -> dict[str, dict]:
    """Generate a realistic 12-month density pattern for the Year heatmap view."""
    summaries: dict[str, dict] = {}
    cur = dt.date(year, 1, 1)
    end = dt.date(year, 12, 31)
    ooo_week_start = mon + dt.timedelta(days=21)  # 3 weeks out
    spring_break = dt.date(year, 4, 6)
    autumn_offsite = dt.date(year, 10, 12)

    while cur <= end:
        iso = cur.isoformat()
        wd = cur.weekday()  # 0=Mon..6=Sun
        doy = cur.timetuple().tm_yday

        # Showcase OOO blocks in a couple months
        if (
            (ooo_week_start <= cur <= ooo_week_start + dt.timedelta(days=2))
            or (spring_break <= cur <= spring_break + dt.timedelta(days=3))
            or (cur == dt.date(year, 8, 14) or cur == dt.date(year, 8, 15))
        ):
            summaries[iso] = {
                "event_count": 1,
                "declined_count": 0,
                "has_ooo": True,
                "has_all_day": True,
            }
        elif wd < 5:
            # Deterministic varied weekday meeting density (1..7 events)
            bucket = (doy * 7 + cur.month * 3 + wd * 5) % 11
            if bucket in (0, 1):
                count = 1
            elif bucket in (2, 3, 4):
                count = 2
            elif bucket in (5, 6, 7):
                count = 4
            elif bucket in (8, 9):
                count = 6
            else:
                count = 7
            has_all_day = (cur.day in (1, 15)) or (
                autumn_offsite <= cur <= autumn_offsite + dt.timedelta(days=1)
            )
            declined = 1 if bucket in (6, 9) else 0
            summaries[iso] = {
                "event_count": count,
                "declined_count": declined,
                "has_ooo": False,
                "has_all_day": has_all_day,
            }
        elif (doy % 19) == 0:
            # Occasional weekend all-day personal / travel item
            summaries[iso] = {
                "event_count": 1,
                "declined_count": 0,
                "has_ooo": False,
                "has_all_day": True,
            }
        cur += dt.timedelta(days=1)

    return summaries


def build_demo_data(anchor_date: dt.date) -> tuple[dict, dict]:
    tz = ZoneInfo(TZ_NAME)
    # Anchor the workweek (Mon..Fri) to the same week as clamp_weekday_for_5day(anchor_date)
    # so cal-dash always opens directly on the populated demo week, even on weekends.
    mon = anchor_date - dt.timedelta(days=anchor_date.weekday())

    tue = mon + dt.timedelta(days=1)
    wed = mon + dt.timedelta(days=2)
    thu = mon + dt.timedelta(days=3)
    fri = mon + dt.timedelta(days=4)
    next_mon = mon + dt.timedelta(days=7)

    alex = make_attendee(USER_EMAIL, "Alex Chen", "accepted", is_self=True, is_organizer=True)
    alex_guest = make_attendee(USER_EMAIL, "Alex Chen", "accepted", is_self=True)
    alex_pending = make_attendee(USER_EMAIL, "Alex Chen", "needsAction", is_self=True)
    alex_maybe = make_attendee(USER_EMAIL, "Alex Chen", "tentative", is_self=True)
    alex_declined = make_attendee(USER_EMAIL, "Alex Chen", "declined", is_self=True)

    priya = make_attendee("priya.patel@example.com", "Priya Patel", "accepted")
    priya_org = make_attendee("priya.patel@example.com", "Priya Patel", "accepted", is_organizer=True)
    sam = make_attendee(
        "sam.rivera@example.com",
        "Sam Rivera",
        "accepted",
        comment="Bringing updated latency benchmarks.",
    )
    jordan = make_attendee("jordan.kim@example.com", "Jordan Kim", "tentative")
    maya = make_attendee("maya.lin@example.com", "Maya Lin", "accepted")
    maya_org = make_attendee("maya.lin@example.com", "Maya Lin", "accepted", is_organizer=True)
    devon = make_attendee("devon.brooks@example.com", "Devon Brooks", "needsAction", optional=True)

    events: list[dict] = []

    # --- Working Locations (Mon..Fri + today if anchor falls on weekend) ---
    work_locs = [
        (mon, "Home", "Home"),
        (tue, "Downtown Office", {"Office": "Downtown Office"}),
        (wed, "Downtown Office", {"Office": "Downtown Office"}),
        (thu, "Home", "Home"),
        (fri, "Cafe", {"Custom": "Roastery Cafe"}),
    ]
    if anchor_date not in {d for d, _, _ in work_locs}:
        work_locs.insert(0, (anchor_date, "Home", "Home"))
    for idx, (d, label, wl) in enumerate(work_locs):
        events.append(
            make_event(
                f"wl_{idx}",
                label,
                start_date=d.isoformat(),
                end_date=(d + dt.timedelta(days=1)).isoformat(),
                all_day=True,
                event_type="workingLocation",
                work_location=wl,
                is_organizer=True,
                transparency="transparent",
            )
        )

    # --- All-Day & OOO Banners ---
    events.append(
        make_event(
            "allday_release",
            "Q3 Launch Readiness Week",
            start_date=mon.isoformat(),
            end_date=(thu + dt.timedelta(days=1)).isoformat(),
            all_day=True,
            is_organizer=True,
            description="Cross-functional launch checklist and final stability verification.",
            attachments=[
                {
                    "title": "Q3 Launch Readiness Checklist",
                    "file_url": "https://docs.google.com/spreadsheets/d/demo-launch-checklist/edit",
                }
            ],
        )
    )
    events.append(
        make_event(
            "ooo_fri_pm",
            "Out of Office — Dental & Travel",
            start_rfc3339=rfc3339(fri, 13, 0, tz),
            end_rfc3339=rfc3339(fri, 17, 30, tz),
            event_type="outOfOffice",
            ooo_decline_mode="newAndExisting",
            ooo_decline_message="Out of office Friday afternoon — back Monday morning.",
            is_organizer=True,
            description="Auto-declining conflicting meetings on Friday afternoon.",
        )
    )
    events.append(
        make_event(
            "ooo_next_week",
            "Out of Office (Long Weekend)",
            start_date=next_mon.isoformat(),
            end_date=(next_mon + dt.timedelta(days=2)).isoformat(),
            all_day=True,
            event_type="outOfOffice",
            ooo_decline_mode="newAndExisting",
            ooo_decline_message="Away on PTO — please reach out to Priya for urgent items.",
            is_organizer=True,
        )
    )

    # --- Recurring Standup (Mon / Wed / Fri 09:30–10:00) ---
    standup_rrule = ["RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR"]
    for idx, d in enumerate([mon, wed, fri]):
        events.append(
            make_event(
                f"standup_series_{d.strftime('%Y%m%d')}",
                "Core Platform Standup",
                start_rfc3339=rfc3339(d, 9, 30, tz),
                end_rfc3339=rfc3339(d, 10, 0, tz),
                recurring_event_id="standup_series",
                recurrence_rules=standup_rrule,
                hangout_link="https://meet.google.com/abc-defg-hij",
                self_rsvp="accepted",
                is_organizer=True,
                attendees=[alex, priya, sam, maya],
                description="15m async blockers + sprint burn-down check.",
                attachments=[
                    {
                        "title": "Sprint 42 Standup Notes",
                        "file_url": "https://docs.google.com/document/d/demo-sprint-notes/edit",
                    }
                ],
            )
        )

    # --- Monday Events ---
    events.append(
        make_event(
            "mon_arch_review",
            "API v3 Architecture Review",
            start_rfc3339=rfc3339(mon, 11, 0, tz),
            end_rfc3339=rfc3339(mon, 12, 0, tz),
            hangout_link="https://meet.google.com/klm-nopq-rst",
            location="400 Market St, San Francisco, CA",
            conference_rooms=["SF-4F-Sequoia (8)"],
            self_rsvp="accepted",
            is_organizer=True,
            attendees=[alex, priya, sam, jordan, devon],
            description=(
                "Deep dive on pagination cursors, idempotency keys, and incremental sync.\n\n"
                "Agenda:\n"
                "1. Sync token error recovery\n"
                "2. Rate-limit backoff telemetry\n"
                "3. Rollout milestones"
            ),
            attachments=[
                {
                    "title": "API v3 Design Spec",
                    "file_url": "https://docs.google.com/document/d/demo-api-v3-spec/edit",
                },
                {
                    "title": "Latency & Quota Model",
                    "file_url": "https://docs.google.com/spreadsheets/d/demo-quota-model/edit",
                },
            ],
        )
    )
    events.append(
        make_event(
            "mon_focus",
            "Focus Time — Perf Profiling",
            start_rfc3339=rfc3339(mon, 14, 0, tz),
            end_rfc3339=rfc3339(mon, 16, 0, tz),
            event_type="focusTime",
            self_rsvp="accepted",
            is_organizer=True,
            description="Heads-down flamegraph analysis and allocator benchmarks.",
        )
    )

    # --- Tuesday: Cascading Overlaps + Peer Same-Start Conflict ---
    events.append(
        make_event(
            "tue_design_sync",
            "Design Systems & TUI Polish",
            start_rfc3339=rfc3339(tue, 10, 0, tz),
            end_rfc3339=rfc3339(tue, 11, 30, tz),
            hangout_link="https://meet.google.com/uvw-xyza-bcd",
            location="550 Howard St, San Francisco, CA",
            conference_rooms=["SF-2F-Cypress (6)"],
            self_rsvp="accepted",
            is_organizer=False,
            organizer_email="priya.patel@example.com",
            attendees=[priya_org, alex_guest, maya, sam],
            description=(
                "Review contrast tokens, dark/light theme parity, and keyboard accessibility.\n"
                "Prep doc linked below."
            ),
            attachments=[
                {
                    "title": "TUI Color & Contrast Audit",
                    "file_url": "https://docs.google.com/document/d/demo-contrast-audit/edit",
                }
            ],
        )
    )
    # Cascading overlap starting 30m later
    events.append(
        make_event(
            "tue_incident_retro",
            "Q2 Reliability Retro (Needs RSVP)",
            start_rfc3339=rfc3339(tue, 10, 30, tz),
            end_rfc3339=rfc3339(tue, 11, 30, tz),
            hangout_link="https://meet.google.com/efg-hijk-lmn",
            self_rsvp="needsAction",
            is_organizer=False,
            organizer_email="maya.lin@example.com",
            attendees=[maya_org, alex_pending, jordan, devon],
            description="Blameless postmortem & action-item ownership review.",
        )
    )
    events.append(
        make_event(
            "tue_lunch",
            "Team Lunch — Ferry Building",
            start_rfc3339=rfc3339(tue, 12, 0, tz),
            end_rfc3339=rfc3339(tue, 13, 0, tz),
            location="1 Ferry Building, San Francisco, CA",
            self_rsvp="accepted",
            is_organizer=False,
            organizer_email="sam.rivera@example.com",
            attendees=[sam, alex_guest, priya, maya],
            description="Celebrating the v0.9 milestone together!",
        )
    )
    # Same-start peer overlap (14:00)
    events.append(
        make_event(
            "tue_tokyo_sync",
            "APAC / Tokyo Partner Sync",
            start_rfc3339=rfc3339(tue, 16, 0, tz),
            end_rfc3339=rfc3339(tue, 17, 0, tz),
            hangout_link="https://meet.google.com/opq-rstu-vwx",
            self_rsvp="accepted",
            is_organizer=True,
            attendees=[alex, maya, jordan],
            description="Cross-timezone checkpoint with the Tokyo engineering team (08:00 JST+1).",
        )
    )
    events.append(
        make_event(
            "tue_peer_conflict",
            "Vendor Security Q&A",
            start_rfc3339=rfc3339(tue, 14, 0, tz),
            end_rfc3339=rfc3339(tue, 15, 0, tz),
            hangout_link="https://meet.google.com/sec-qnaa-xyz",
            self_rsvp="tentative",
            is_organizer=False,
            organizer_email="jordan.kim@example.com",
            attendees=[jordan, alex_maybe, devon],
            description="SOC2 controls walkthrough and OAuth PKCE review.",
        )
    )
    events.append(
        make_event(
            "tue_peer_conflict_2",
            "1:1 Alex / Priya",
            start_rfc3339=rfc3339(tue, 14, 0, tz),
            end_rfc3339=rfc3339(tue, 14, 45, tz),
            recurring_event_id="one_on_one_priya",
            recurrence_rules=["RRULE:FREQ=WEEKLY;BYDAY=TU"],
            hangout_link="https://meet.google.com/one-priy-aaa",
            self_rsvp="accepted",
            is_organizer=True,
            attendees=[alex, priya],
            description="Weekly 1:1 — roadmap priorities, hiring, and Q3 scope.",
            attachments=[
                {
                    "title": "Alex & Priya 1:1 Running Notes",
                    "file_url": "https://docs.google.com/document/d/demo-1on1-notes/edit",
                }
            ],
        )
    )

    # --- Wednesday Events ---
    events.append(
        make_event(
            "wed_product_demo",
            "Product Demo & Bug Bash",
            start_rfc3339=rfc3339(wed, 11, 0, tz),
            end_rfc3339=rfc3339(wed, 12, 0, tz),
            hangout_link="https://meet.google.com/bug-bash-123",
            location="550 Howard St, San Francisco, CA",
            conference_rooms=["SF-3F-Redwood (12)"],
            self_rsvp="accepted",
            is_organizer=False,
            organizer_email="priya.patel@example.com",
            attendees=[priya_org, alex_guest, sam, maya, jordan],
            description="Live walkthrough of cal-dash NL quick command and cross-dash routing.",
        )
    )
    events.append(
        make_event(
            "wed_declined_opt",
            "Optional All-Hands Rehearsal",
            start_rfc3339=rfc3339(wed, 13, 30, tz),
            end_rfc3339=rfc3339(wed, 14, 30, tz),
            self_rsvp="declined",
            is_organizer=False,
            organizer_email="devon.brooks@example.com",
            attendees=[devon, alex_declined, sam],
            description="Dry run for next week's engineering all-hands.",
        )
    )
    events.append(
        make_event(
            "wed_hiring_debrief",
            "Staff Eng Loop Debrief",
            start_rfc3339=rfc3339(wed, 15, 0, tz),
            end_rfc3339=rfc3339(wed, 15, 45, tz),
            hangout_link="https://meet.google.com/hir-debr-456",
            self_rsvp="needsAction",
            is_organizer=False,
            organizer_email="maya.lin@example.com",
            attendees=[maya_org, alex_pending, priya],
            description="Final scorecard calibration and next steps.",
        )
    )

    # --- Thursday Events ---
    events.append(
        make_event(
            "thu_deep_work",
            "Focus Time — Release Engineering",
            start_rfc3339=rfc3339(thu, 9, 0, tz),
            end_rfc3339=rfc3339(thu, 11, 0, tz),
            event_type="focusTime",
            self_rsvp="accepted",
            is_organizer=True,
            description="Tagging binaries, updating docs, and running regression suite.",
        )
    )
    events.append(
        make_event(
            "thu_roadmap",
            "Q4 Roadmap & Headcount Planning",
            start_rfc3339=rfc3339(thu, 11, 30, tz),
            end_rfc3339=rfc3339(thu, 12, 30, tz),
            hangout_link="https://meet.google.com/rmp-plan-789",
            self_rsvp="accepted",
            is_organizer=True,
            attendees=[alex, priya, maya, sam, jordan],
            description="Finalize Q4 bets and engineering staffing allocations.",
            attachments=[
                {
                    "title": "Q4 Roadmap & Staffing Sheet",
                    "file_url": "https://docs.google.com/spreadsheets/d/demo-q4-roadmap/edit",
                }
            ],
        )
    )
    events.append(
        make_event(
            "thu_coffee_chat",
            "Coffee Chat — Sam & Alex",
            start_rfc3339=rfc3339(thu, 14, 30, tz),
            end_rfc3339=rfc3339(thu, 15, 0, tz),
            location="Blue Bottle Ferry Building, San Francisco, CA",
            self_rsvp="tentative",
            is_organizer=False,
            organizer_email="sam.rivera@example.com",
            attendees=[sam, alex_maybe],
            description="Informal catch-up on Rust async patterns and workspace ergonomics.",
        )
    )
    events.append(
        make_event(
            "thu_apac_handoff",
            "Tokyo Oncall Handoff",
            start_rfc3339=rfc3339(thu, 16, 30, tz),
            end_rfc3339=rfc3339(thu, 17, 15, tz),
            recurring_event_id="tokyo_handoff",
            recurrence_rules=["RRULE:FREQ=WEEKLY;BYDAY=TH"],
            hangout_link="https://meet.google.com/tyo-hand-001",
            self_rsvp="accepted",
            is_organizer=False,
            organizer_email="maya.lin@example.com",
            attendees=[maya_org, alex_guest, jordan],
            description="Review active alerts and upcoming maintenance windows.",
        )
    )

    # --- Friday Events ---
    events.append(
        make_event(
            "fri_sprint_review",
            "Sprint 42 Review & Retrospective",
            start_rfc3339=rfc3339(fri, 10, 30, tz),
            end_rfc3339=rfc3339(fri, 11, 30, tz),
            hangout_link="https://meet.google.com/spr-retr-999",
            self_rsvp="accepted",
            is_organizer=True,
            attendees=[alex, priya, sam, maya, jordan, devon],
            description="Demo completed tickets and vote on top retro improvements.",
            attachments=[
                {
                    "title": "Sprint 42 Retro Board",
                    "file_url": "https://docs.google.com/document/d/demo-sprint-retro/edit",
                }
            ],
        )
    )

    year_summaries = {
        str(mon.year): build_year_summaries(mon.year, mon),
    }
    if (mon + dt.timedelta(days=30)).year != mon.year:
        ny = (mon + dt.timedelta(days=30)).year
        year_summaries[str(ny)] = build_year_summaries(ny, mon)

    cache = {
        "events": events,
        "master_recurrence": {
            "standup_series": standup_rrule,
            "one_on_one_priya": ["RRULE:FREQ=WEEKLY;BYDAY=TU"],
            "tokyo_handoff": ["RRULE:FREQ=WEEKLY;BYDAY=TH"],
        },
        "working_hours": {
            "enabled": True,
            "by_weekday": [
                [[540, 1080]],  # Mon 09:00-18:00
                [[540, 1080]],  # Tue
                [[540, 1080]],  # Wed
                [[540, 1080]],  # Thu
                [[540, 1080]],  # Fri
                [],             # Sat
                [],             # Sun
            ],
        },
        "year_summaries": year_summaries,
        "user_email": USER_EMAIL,
        "user_timezone": TZ_NAME,
        "secondary_timezone": SECONDARY_TZ_NAME,
        "timezone": TZ_NAME,
        "last_synced_rfc3339": dt.datetime.now(dt.timezone.utc).isoformat(),
    }

    state = {
        "view": "week",
        "seven_day_mode": False,
        "show_declined": True,
        "rows_per_hour": 4,
        "schedule_cozy": True,
        "timezone": TZ_NAME,
        "secondary_timezone": SECONDARY_TZ_NAME,
    }
    return cache, state


def main() -> int:
    if len(sys.argv) < 2:
        print(f"Usage: {sys.argv[0]} <xdg_root_dir> [YYYY-MM-DD]", file=sys.stderr)
        return 1

    root = Path(sys.argv[1])
    if len(sys.argv) >= 3:
        anchor = dt.date.fromisoformat(sys.argv[2])
    else:
        anchor = dt.datetime.now(ZoneInfo(TZ_NAME)).date()

    cache_dir = root / "cache" / "cal-dash"
    data_dir = root / "data" / "cal-dash"
    config_dir = root / "config" / "cal-dash"
    for d in (cache_dir, data_dir, config_dir):
        d.mkdir(parents=True, exist_ok=True)

    cache, state = build_demo_data(anchor)
    (cache_dir / "cache.json").write_text(json.dumps(cache, indent=2) + "\n", encoding="utf-8")
    (data_dir / "state.json").write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
