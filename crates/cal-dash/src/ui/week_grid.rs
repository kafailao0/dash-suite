//! Day, Week (5d/7d), and 4-Day interactive hourly grid renderer with cascading overlap layout,
//! dual-timezone gutter, working location & all-day strips, rich Day cards, and live now marker.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, NaiveDate, Timelike};
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::icons;
use crate::models::{
    active_tz, convert_grid_slot_to_tz, now_local, secondary_tz, start_of_week, tz_short_abbrev,
    CalendarEvent, CalendarView, RsvpStatus, WorkingHoursSchedule,
};
use crate::move_slots::CandidateSlot;
use crate::ui::status_bar::truncate_display;

/// Computed grid placement for a single timed event in a day column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayEventLayout {
    pub event_id: String,
    pub start_min: u32,
    pub end_min: u32,
    pub top_row: u16,
    pub bottom_row: u16,
    pub height: u16,
    pub cascade_depth: u16,
    pub peer_idx: usize,
    pub peer_count: usize,
    pub extends_under_peers: bool,
    pub peer_clear_row: u16,
    pub x: u16,
    pub width: u16,
    pub full_avail_x: u16,
    pub full_avail_width: u16,
    pub visible_text_rows: u16,
}

/// Compute the visible column dates for Day, Week (5d/7d), or 4-Day views.
pub fn visible_dates_for_grid(
    view: CalendarView,
    selected_date: NaiveDate,
    seven_day_mode: bool,
) -> Vec<NaiveDate> {
    match view {
        CalendarView::Day => vec![selected_date],
        CalendarView::FourDay => (0..4).map(|i| selected_date + Duration::days(i)).collect(),
        CalendarView::Week => {
            let start = start_of_week(selected_date, seven_day_mode);
            let count = if seven_day_mode { 7 } else { 5 };
            (0..count).map(|i| start + Duration::days(i)).collect()
        }
        _ => vec![selected_date],
    }
}

/// Compute cascading overlap + same-start peer-split layout for all timed events on `date`.
///
/// Sorting rule: `(start_min ASC, end_min DESC, is_declined ASC, id ASC)`.
pub fn layout_day_events(
    events: &[&CalendarEvent],
    date: NaiveDate,
    col_x: u16,
    col_w: u16,
    rows_per_hour: u16,
) -> Vec<DayEventLayout> {
    if events.is_empty() || col_w == 0 || rows_per_hour == 0 {
        return Vec::new();
    }

    let total_rows = 24u16.saturating_mul(rows_per_hour);
    let mut sorted: Vec<(&CalendarEvent, u32, u32, bool)> = events
        .iter()
        .map(|&ev| {
            let s = ev.start_minutes(date);
            let e = ev.end_minutes(date).max(s + 1).min(1440);
            let declined = ev.self_rsvp == RsvpStatus::Declined;
            (ev, s, e, declined)
        })
        .collect();

    sorted.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });

    let indent_step: u16 = if col_w >= 16 { 2 } else { 1 };
    let max_indent: u16 = col_w / 3;

    // Pass 1: compute rows and cascade_depth
    struct Draft {
        event_id: String,
        start_min: u32,
        end_min: u32,
        top_row: u16,
        bottom_row: u16,
        cascade_depth: u16,
    }

    let mut drafts: Vec<Draft> = Vec::with_capacity(sorted.len());
    for (ev, start_min, end_min, _) in &sorted {
        let top_row = ((u32::from(rows_per_hour) * *start_min) / 60) as u16;
        let raw_bottom = (u32::from(rows_per_hour) * *end_min).div_ceil(60) as u16;
        let top_row = top_row.min(total_rows.saturating_sub(1));
        let bottom_row = raw_bottom.max(top_row + 1).min(total_rows);

        // Strictly earlier overlapping events raise cascade_depth.
        let mut depth = 0u16;
        for prev in &drafts {
            if prev.start_min < *start_min && prev.end_min > *start_min {
                depth = depth.max(prev.cascade_depth + 1);
            }
        }

        drafts.push(Draft {
            event_id: ev.id.clone(),
            start_min: *start_min,
            end_min: *end_min,
            top_row,
            bottom_row,
            cascade_depth: depth,
        });
    }

    // Pass 2: same-start peer splitting with `extends_under_peers`
    // Group by `(cascade_depth, top_row)` so simultaneous cards split horizontally cleanly.
    let mut group_indices: HashMap<(u16, u16), Vec<usize>> = HashMap::new();
    for (idx, d) in drafts.iter().enumerate() {
        group_indices
            .entry((d.cascade_depth, d.top_row))
            .or_default()
            .push(idx);
    }

    let mut layouts: Vec<DayEventLayout> = Vec::with_capacity(drafts.len());
    for (idx, d) in drafts.iter().enumerate() {
        let indent = d.cascade_depth.saturating_mul(indent_step).min(max_indent);
        let full_avail_x = col_x + indent;
        let full_avail_w = col_w.saturating_sub(indent).max(1);

        let peers = &group_indices[&(d.cascade_depth, d.top_row)];
        let peer_count = peers.len();
        let peer_idx = peers.iter().position(|&p| p == idx).unwrap_or(0);

        let (x, width, extends_under_peers, peer_clear_row) = if peer_count <= 1 {
            (full_avail_x, full_avail_w, false, d.bottom_row)
        } else {
            let base_w = (full_avail_w / peer_count as u16).max(1);
            let rem = full_avail_w.saturating_sub(base_w * peer_count as u16);
            let mut offset = 0u16;
            for p in 0..peer_idx {
                offset += base_w + u16::from((p as u16) < rem);
            }
            let my_w = (base_w + u16::from((peer_idx as u16) < rem))
                .min(full_avail_w.saturating_sub(offset))
                .max(1);
            let px = (full_avail_x + offset).min(col_x + col_w.saturating_sub(1));

            // Longest peer at index 0 can extend full width below shorter right peers
            let max_other_bottom = peers
                .iter()
                .filter(|&&p| p != idx)
                .map(|&p| drafts[p].bottom_row)
                .max()
                .unwrap_or(d.bottom_row);
            let extends = peer_idx == 0 && d.bottom_row > max_other_bottom;
            (px, my_w, extends, max_other_bottom)
        };

        let height = d.bottom_row.saturating_sub(d.top_row).max(1);
        layouts.push(DayEventLayout {
            event_id: d.event_id.clone(),
            start_min: d.start_min,
            end_min: d.end_min,
            top_row: d.top_row,
            bottom_row: d.bottom_row,
            height,
            cascade_depth: d.cascade_depth,
            peer_idx,
            peer_count,
            extends_under_peers,
            peer_clear_row,
            x,
            width,
            full_avail_x,
            full_avail_width: full_avail_w,
            visible_text_rows: height,
        });
    }

    // Pass 3: occlusion-aware text height clamping
    let n = layouts.len();
    for i in 0..n {
        let mut earliest_occluder: Option<u16> = None;
        let ix1 = layouts[i].x;
        let ix2 = layouts[i].x + layouts[i].width;
        for j in (i + 1)..n {
            let l_top = layouts[j].top_row;
            if l_top <= layouts[i].top_row || l_top >= layouts[i].bottom_row {
                continue;
            }
            let jx1 = layouts[j].x;
            let jx2 = layouts[j].x + layouts[j].width;
            if jx1 < ix2 && ix1 < jx2 {
                earliest_occluder = Some(match earliest_occluder {
                    Some(cur) => cur.min(l_top),
                    None => l_top,
                });
            }
        }
        if let Some(occ_top) = earliest_occluder {
            layouts[i].visible_text_rows = occ_top.saturating_sub(layouts[i].top_row).max(1);
        }
    }

    layouts
}

/// Interactive Move Mode overlay state rendered on top of the hourly grid.
pub struct MoveOverlayProps<'a> {
    pub moving_event_id: &'a str,
    pub moving_event_summary: &'a str,
    pub slots: &'a [CandidateSlot],
    pub cursor_slot_idx: Option<usize>,
}

/// Parameters for rendering the Day / Week / 4-Day hourly grid.
pub struct WeekGridProps<'a> {
    pub view: CalendarView,
    pub selected_date: NaiveDate,
    pub seven_day_mode: bool,
    pub rows_per_hour: u16,
    pub scroll_row: u16,
    pub events: &'a [&'a CalendarEvent],
    pub selected_event_id: Option<&'a str>,
    pub working_hours: &'a WorkingHoursSchedule,
    pub conflicting_by_date: &'a HashMap<NaiveDate, HashSet<String>>,
    pub move_overlay: Option<&'a MoveOverlayProps<'a>>,
    pub cursor_visible: bool,
}

/// Render Day, Week (5d/7d), or 4-Day grid view into `area`.
/// Returns the visible body height (in rows) so the app can clamp scroll bounds accurately.
pub fn render_week_grid(area: Rect, buf: &mut Buffer, props: &WeekGridProps<'_>) -> u16 {
    if area.width < 20 || area.height < 6 {
        return 0;
    }

    // Clear grid area with transparent base style
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    let dates = visible_dates_for_grid(props.view, props.selected_date, props.seven_day_mode);
    let num_cols = dates.len().max(1);
    let today = now_local().date_naive();
    let now = now_local();
    let primary_tz = active_tz();
    let sec_tz = if area.width >= 70 {
        secondary_tz()
    } else {
        None
    };

    let sec_gutter_w: u16 = if sec_tz.is_some() { 8 } else { 0 }; // 7 chars + │ divider
    let primary_gutter_w: u16 = 7;
    let total_gutter_w = sec_gutter_w + primary_gutter_w;
    let sec_x = area.x;
    let primary_x = area.x + sec_gutter_w;
    let grid_x = primary_x + primary_gutter_w;
    let grid_w = area.width.saturating_sub(total_gutter_w);
    if grid_w < num_cols as u16 * 4 {
        return 0;
    }

    // Partition columns with 1-col vertical dividers (`│`) between columns
    let div_count = num_cols as u16; // 1 leading divider before col 0 + between cols
    let usable_w = grid_w.saturating_sub(div_count);
    let base_col_w = (usable_w / num_cols as u16).max(1);
    let rem_w = usable_w.saturating_sub(base_col_w * num_cols as u16);

    let mut col_rects: Vec<(u16, u16)> = Vec::with_capacity(num_cols); // (x, w)
    let mut cur_x = grid_x;
    for i in 0..num_cols {
        cur_x += 1; // divider cell at cur_x - 1
        let cw = base_col_w + u16::from((i as u16) < rem_w);
        col_rects.push((cur_x, cw));
        cur_x += cw;
    }

    // Collect per-day working locations, all-day banners, and timed events
    let mut work_locs: Vec<Option<String>> = vec![None; num_cols];
    let mut all_day_by_col: Vec<Vec<&CalendarEvent>> = vec![Vec::new(); num_cols];
    let mut timed_by_col: Vec<Vec<&CalendarEvent>> = vec![Vec::new(); num_cols];

    for (ci, &date) in dates.iter().enumerate() {
        for &ev in props.events {
            if !ev.occurs_on_date(date) {
                continue;
            }
            if ev.event_type == "workingLocation" {
                if let Some(ref wl) = ev.work_location {
                    work_locs[ci] = Some(wl.badge_text());
                } else {
                    work_locs[ci] = Some(ev.summary.clone());
                }
            } else if ev.is_all_day_banner() {
                all_day_by_col[ci].push(ev);
            } else {
                timed_by_col[ci].push(ev);
            }
        }
    }

    let has_work_loc_row = work_locs.iter().any(Option::is_some);
    let max_all_day = all_day_by_col.iter().map(Vec::len).max().unwrap_or(0);
    let all_day_rows = max_all_day.min(3) as u16;

    // Header rows:
    // row 0: day header pills
    // optional row: working location
    // optional rows (0..=3): all-day strip
    // 1 row: horizontal separator ─/┼
    let mut y = area.y;
    let div_style = Style::default().fg(theme::MOCHA_SURFACE1);

    // Gutter TZ labels on Row 0: Secondary TZ (left) | Primary TZ (right)
    if let Some(stz) = sec_tz {
        let s_abbrev = tz_short_abbrev(stz, props.selected_date);
        buf.set_line(
            sec_x,
            y,
            &Line::from(Span::styled(
                format!("{:>6} ", truncate_display(&s_abbrev, 6)),
                Style::default()
                    .fg(theme::MOCHA_SAPPHIRE)
                    .add_modifier(Modifier::BOLD),
            )),
            7,
        );
        buf[(sec_x + 7, y)].set_symbol("│").set_style(div_style);

        let p_abbrev = tz_short_abbrev(primary_tz, props.selected_date);
        buf.set_line(
            primary_x,
            y,
            &Line::from(Span::styled(
                format!("{:>6} ", truncate_display(&p_abbrev, 6)),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::BOLD),
            )),
            primary_gutter_w,
        );
    } else {
        buf.set_line(
            primary_x,
            y,
            &Line::from(Span::styled(
                " Time  ",
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT0)
                    .add_modifier(Modifier::BOLD),
            )),
            primary_gutter_w,
        );
    }

    // Row 0: Day header pills
    for (ci, &date) in dates.iter().enumerate() {
        let (cx, cw) = col_rects[ci];
        buf[(cx - 1, y)].set_symbol("│").set_style(div_style);

        let is_sel = date == props.selected_date;
        let is_today = date == today;
        let label = if cw >= 14 {
            date.format("%a %b %-d").to_string()
        } else {
            date.format("%a %-d").to_string()
        };

        let line = if is_sel {
            Line::from(vec![
                Span::styled(icons::PILL_LEFT, Style::default().fg(theme::MOCHA_BLUE)),
                Span::styled(
                    format!(" {label} "),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_BLUE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(icons::PILL_RIGHT, Style::default().fg(theme::MOCHA_BLUE)),
            ])
        } else if is_today {
            Line::from(vec![
                Span::styled(icons::PILL_LEFT, Style::default().fg(theme::MOCHA_PEACH)),
                Span::styled(
                    format!(" {label} "),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_PEACH)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(icons::PILL_RIGHT, Style::default().fg(theme::MOCHA_PEACH)),
            ])
        } else {
            Line::from(Span::styled(
                format!(" {label}"),
                Style::default()
                    .fg(theme::MOCHA_SUBTEXT1)
                    .add_modifier(Modifier::BOLD),
            ))
        };

        let lw = line.width() as u16;
        let offset = cw.saturating_sub(lw) / 2;
        buf.set_line(cx + offset, y, &line, cw.saturating_sub(offset));
    }
    y += 1;

    // Optional Working Location row
    if has_work_loc_row && y < area.y + area.height {
        if sec_tz.is_some() {
            buf[(sec_x + 7, y)].set_symbol("│").set_style(div_style);
        }
        buf.set_line(
            primary_x,
            y,
            &Line::from(Span::styled("  Loc  ", theme::dim_style())),
            primary_gutter_w,
        );
        for (ci, wl_opt) in work_locs.iter().enumerate() {
            let (cx, cw) = col_rects[ci];
            buf[(cx - 1, y)].set_symbol("│").set_style(div_style);
            if let Some(ref badge) = wl_opt {
                let text = truncate_display(badge, usize::from(cw.saturating_sub(1)));
                buf.set_line(
                    cx + 1,
                    y,
                    &Line::from(Span::styled(text, Style::default().fg(theme::MOCHA_TEAL))),
                    cw.saturating_sub(1),
                );
            }
        }
        y += 1;
    }

    // Optional All-Day banner strip (0..=3 rows with (+N) overflow)
    for row_idx in 0..all_day_rows {
        if y >= area.y + area.height {
            break;
        }
        if sec_tz.is_some() {
            buf[(sec_x + 7, y)].set_symbol("│").set_style(div_style);
        }
        if row_idx == 0 {
            buf.set_line(
                primary_x,
                y,
                &Line::from(Span::styled(
                    "AllDay ",
                    Style::default()
                        .fg(theme::MOCHA_YELLOW)
                        .add_modifier(Modifier::BOLD),
                )),
                primary_gutter_w,
            );
        }
        for (ci, col_events) in all_day_by_col.iter().enumerate() {
            let (cx, cw) = col_rects[ci];
            buf[(cx - 1, y)].set_symbol("│").set_style(div_style);
            let r = usize::from(row_idx);
            if r >= col_events.len() {
                continue;
            }
            if row_idx == 2 && col_events.len() > 3 {
                let overflow = col_events.len() - 2;
                let text = format!(" (+{overflow})");
                buf.set_line(
                    cx,
                    y,
                    &Line::from(Span::styled(
                        truncate_display(&text, usize::from(cw)),
                        Style::default()
                            .fg(theme::MOCHA_OVERLAY1)
                            .add_modifier(Modifier::BOLD),
                    )),
                    cw,
                );
            } else {
                let ev = col_events[r];
                let is_sel = props.selected_event_id == Some(ev.id.as_str());
                let is_ooo = ev.event_type == "outOfOffice";
                let is_declined = ev.self_rsvp == RsvpStatus::Declined;
                let icon = if is_ooo { icons::OOO } else { icons::CALENDAR };

                let (fg, bg, bold, crossed) = if is_sel {
                    (theme::MOCHA_CRUST, theme::MOCHA_BLUE, true, false)
                } else if is_ooo {
                    (theme::MOCHA_MAROON, theme::MOCHA_SURFACE0, true, false)
                } else if is_declined {
                    (theme::MOCHA_OVERLAY0, theme::MOCHA_SURFACE0, false, true)
                } else {
                    (theme::MOCHA_YELLOW, theme::MOCHA_SURFACE0, true, false)
                };

                let fill_style = Style::default().fg(fg).bg(bg);
                for x in cx..cx + cw {
                    buf[(x, y)].set_symbol(" ").set_style(fill_style);
                }

                let mut text_style = fill_style;
                if bold {
                    text_style = text_style.add_modifier(Modifier::BOLD);
                }
                if crossed {
                    text_style = text_style.add_modifier(Modifier::CROSSED_OUT);
                }

                let raw_label = if is_sel {
                    let cur = if props.cursor_visible { "▶ " } else { "  " };
                    format!("{cur}{icon} {}", ev.summary)
                } else {
                    format!(" {icon} {}", ev.summary)
                };
                let display = truncate_display(&raw_label, usize::from(cw));
                buf.set_line(cx, y, &Line::from(Span::styled(display, text_style)), cw);
            }
        }
        y += 1;
    }

    // Horizontal header separator ─/┼
    if y < area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol("─").set_style(div_style);
        }
        if sec_tz.is_some() {
            buf[(sec_x + 7, y)].set_symbol("┼").set_style(div_style);
        }
        for &(cx, _) in &col_rects {
            buf[(cx - 1, y)].set_symbol("┼").set_style(div_style);
        }
        y += 1;
    }

    let body_top = y;
    let body_h = (area.y + area.height).saturating_sub(body_top);
    if body_h == 0 {
        return 0;
    }

    let total_grid_rows = 24u16.saturating_mul(props.rows_per_hour);
    let max_scroll = total_grid_rows.saturating_sub(body_h);
    let scroll_row = props.scroll_row.min(max_scroll);

    // Compute current time row
    let now_mins = now.hour() * 60 + now.minute();
    let now_row = ((u32::from(props.rows_per_hour) * now_mins) / 60) as u16;
    let now_in_view = now_row >= scroll_row && now_row < scroll_row + body_h;
    let today_col_idx = dates.iter().position(|&d| d == today);

    // Step 1: Render time gutters (Secondary left | Primary right), :30 ticks, hour gridlines (`⠉`), and dividers (`│`)
    let gridline_style = Style::default().fg(theme::MOCHA_SURFACE1);
    let tick_style = Style::default().fg(theme::MOCHA_OVERLAY0);
    let sec_time_style = Style::default().fg(theme::MOCHA_SAPPHIRE);
    let delta_style = Style::default()
        .fg(theme::MOCHA_PEACH)
        .add_modifier(Modifier::BOLD);
    let off_hours_bg = Color::Reset;
    let _ = props.working_hours;

    let mut prev_sec_day_delta: Option<i32> = None;

    for screen_r in 0..body_h {
        let grid_r = scroll_row + screen_r;
        let screen_y = body_top + screen_r;
        if grid_r >= total_grid_rows {
            break;
        }
        let sub_row = grid_r % props.rows_per_hour;
        let is_hour = sub_row == 0;
        let is_half_hour = props.rows_per_hour >= 4 && sub_row == props.rows_per_hour / 2;
        let hour = grid_r / props.rows_per_hour;

        if sec_tz.is_some() {
            buf[(sec_x + 7, screen_y)]
                .set_symbol("│")
                .set_style(div_style);
        }

        // Secondary TZ gutter (left) — deduplicate +1/-1 rollover marker across consecutive hours
        if let Some(stz) = sec_tz {
            if is_hour {
                let (sh, sm, delta) = convert_grid_slot_to_tz(
                    props.selected_date,
                    primary_tz,
                    u32::from(hour) * 60,
                    stz,
                );
                let show_delta = delta != 0
                    && (prev_sec_day_delta.is_none() || prev_sec_day_delta != Some(delta));
                prev_sec_day_delta = Some(delta);

                let line = if show_delta {
                    let delta_str = if delta > 0 {
                        format!("+{delta}")
                    } else {
                        format!("{delta}")
                    };
                    Line::from(vec![
                        Span::styled(format!("{:02}:{:02}", sh, sm), sec_time_style),
                        Span::styled(delta_str, delta_style),
                    ])
                } else {
                    Line::from(Span::styled(
                        format!(" {:02}:{:02} ", sh, sm),
                        sec_time_style,
                    ))
                };
                buf.set_line(sec_x, screen_y, &line, 7);
            } else if is_half_hour {
                let (_, sm, _) = convert_grid_slot_to_tz(
                    props.selected_date,
                    primary_tz,
                    u32::from(hour) * 60 + 30,
                    stz,
                );
                buf.set_line(
                    sec_x,
                    screen_y,
                    &Line::from(Span::styled(format!("   :{:02} ", sm), tick_style)),
                    7,
                );
            }
        }

        // Primary gutter (right, adjacent to day columns)
        if is_hour {
            let label = format!(" {:02}:00 ", hour);
            buf.set_line(
                primary_x,
                screen_y,
                &Line::from(Span::styled(label, theme::muted_style())),
                primary_gutter_w,
            );
        } else if is_half_hour {
            buf.set_line(
                primary_x,
                screen_y,
                &Line::from(Span::styled("   :30 ", tick_style)),
                primary_gutter_w,
            );
        }

        // Columns: dividers + hour gridlines `⠉`
        for (ci, &(cx, cw)) in col_rects.iter().enumerate() {
            let is_sel_col = dates[ci] == props.selected_date;
            let border_c = if is_sel_col {
                Style::default().fg(theme::MOCHA_SURFACE2)
            } else {
                div_style
            };
            buf[(cx - 1, screen_y)].set_symbol("│").set_style(border_c);

            if is_hour {
                for x in cx..cx + cw {
                    buf[(x, screen_y)]
                        .set_symbol("⠉")
                        .set_style(gridline_style.bg(off_hours_bg));
                }
            }
        }
    }

    // Step 2: Paint timed event cards per column (z-order with selected card painted LAST on top)
    let is_day_view = props.view == CalendarView::Day;
    for (ci, &date) in dates.iter().enumerate() {
        let (cx, cw) = col_rects[ci];
        let layouts = layout_day_events(&timed_by_col[ci], date, cx, cw, props.rows_per_hour);
        let event_by_id: HashMap<&str, &CalendarEvent> = timed_by_col[ci]
            .iter()
            .map(|&e| (e.id.as_str(), e))
            .collect();
        let conflicts = props.conflicting_by_date.get(&date);

        let moving_id = props.move_overlay.map(|m| m.moving_event_id);
        let mut selected_pair: Option<(&DayEventLayout, &CalendarEvent)> = None;
        for layout in &layouts {
            let Some(&ev) = event_by_id.get(layout.event_id.as_str()) else {
                continue;
            };
            let is_moving_src = moving_id == Some(ev.id.as_str());
            let is_sel = !is_moving_src && props.selected_event_id == Some(ev.id.as_str());
            if is_sel || is_moving_src {
                selected_pair = Some((layout, ev));
                continue;
            }
            let is_conflict = conflicts.is_some_and(|set| set.contains(&ev.id));
            paint_event_card(
                buf,
                layout,
                ev,
                false,
                false,
                is_conflict,
                is_day_view,
                props.cursor_visible,
                body_top,
                body_h,
                scroll_row,
            );
        }

        // Paint selected / moving source card LAST on top for unobstructed readability.
        if let Some((layout, ev)) = selected_pair {
            let is_moving_src = moving_id == Some(ev.id.as_str());
            let is_conflict = conflicts.is_some_and(|set| set.contains(&ev.id));
            paint_event_card(
                buf,
                layout,
                ev,
                !is_moving_src,
                is_moving_src,
                is_conflict,
                is_day_view,
                props.cursor_visible,
                body_top,
                body_h,
                scroll_row,
            );
        }

        // Step 2b: Paint Interactive Move Mode candidate slots on this day column
        if let Some(overlay) = props.move_overlay {
            let mut focused_slot: Option<&CandidateSlot> = None;
            for (s_idx, slot) in overlay.slots.iter().enumerate() {
                if slot.date != date {
                    continue;
                }
                if overlay.cursor_slot_idx == Some(s_idx) {
                    focused_slot = Some(slot);
                    continue;
                }
                paint_move_slot(
                    buf,
                    slot,
                    false,
                    overlay.moving_event_summary,
                    cx,
                    cw,
                    props.rows_per_hour,
                    body_top,
                    body_h,
                    scroll_row,
                );
            }
            if let Some(slot) = focused_slot {
                paint_move_slot(
                    buf,
                    slot,
                    true,
                    overlay.moving_event_summary,
                    cx,
                    cw,
                    props.rows_per_hour,
                    body_top,
                    body_h,
                    scroll_row,
                );
            }
        }
    }

    // Step 3: Live current-time marker (on-screen line + gutter ●HH:MM, or off-screen ▲/▼ badge)
    if now_in_view {
        let screen_y = body_top + (now_row - scroll_row);
        let now_style = Style::default()
            .fg(theme::MOCHA_PEACH)
            .add_modifier(Modifier::BOLD);
        let now_label = format!("●{:02}:{:02} ", now.hour(), now.minute());
        buf.set_line(
            primary_x,
            screen_y,
            &Line::from(Span::styled(now_label, now_style)),
            primary_gutter_w,
        );
        if let Some(stz) = sec_tz {
            let sec_now = now.with_timezone(&stz);
            let sec_label = format!(" {:02}:{:02} ", sec_now.hour(), sec_now.minute());
            buf.set_line(
                sec_x,
                screen_y,
                &Line::from(Span::styled(sec_label, now_style)),
                7,
            );
        }

        let other_line_style = Style::default().fg(theme::MOCHA_SURFACE2);
        for (ci, &(cx, cw)) in col_rects.iter().enumerate() {
            if Some(ci) == today_col_idx {
                buf[(cx - 1, screen_y)].set_symbol("●").set_style(now_style);
                for x in cx..cx + cw {
                    let cell = &mut buf[(x, screen_y)];
                    if (cell.symbol() == " " || cell.symbol() == "⠉") && cell.bg == Color::Reset {
                        cell.set_symbol("═").set_style(now_style);
                    }
                }
            } else {
                for x in cx..cx + cw {
                    let cell = &mut buf[(x, screen_y)];
                    if (cell.symbol() == " " || cell.symbol() == "⠉") && cell.bg == Color::Reset {
                        cell.set_symbol("─").set_style(other_line_style);
                    }
                }
            }
        }
    } else if let Some(tci) = today_col_idx {
        let (cx, cw) = col_rects[tci];
        let (arrow, edge_y) = if now_row < scroll_row {
            ("▲", body_top)
        } else {
            ("▼", body_top + body_h.saturating_sub(1))
        };
        let badge = if let Some(stz) = sec_tz {
            let sec_now = now.with_timezone(&stz);
            format!(
                " {arrow} ●{:02}:{:02} ({:02}:{:02}) Now ",
                now.hour(),
                now.minute(),
                sec_now.hour(),
                sec_now.minute()
            )
        } else {
            format!(" {arrow} ●{:02}:{:02} Now ", now.hour(), now.minute())
        };
        let display_badge = truncate_display(&badge, usize::from(cw));
        let badge_w = (display_badge.width() as u16).min(cw);
        let bx = cx + cw.saturating_sub(badge_w);
        let badge_style = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_PEACH)
            .add_modifier(Modifier::BOLD);
        buf.set_line(
            bx,
            edge_y,
            &Line::from(Span::styled(display_badge, badge_style)),
            badge_w,
        );
    }

    body_h
}

/// Determine `(fg, bg, accent)` colors for an event card.
fn card_palette(ev: &CalendarEvent, is_selected: bool) -> (Color, Color, Color) {
    if is_selected {
        return (theme::MOCHA_CRUST, theme::MOCHA_BLUE, theme::MOCHA_CRUST);
    }
    match ev.event_type.as_str() {
        "focusTime" => (theme::MOCHA_TEXT, theme::MOCHA_SURFACE0, theme::MOCHA_TEAL),
        "outOfOffice" => (
            theme::MOCHA_TEXT,
            theme::MOCHA_SURFACE0,
            theme::MOCHA_MAROON,
        ),
        _ => match ev.self_rsvp {
            RsvpStatus::Accepted => (theme::MOCHA_TEXT, theme::MOCHA_SURFACE0, theme::MOCHA_BLUE),
            RsvpStatus::NeedsAction => (
                theme::MOCHA_TEXT,
                theme::MOCHA_SURFACE0,
                theme::MOCHA_YELLOW,
            ),
            RsvpStatus::Tentative => (theme::MOCHA_TEXT, theme::MOCHA_SURFACE0, theme::MOCHA_PEACH),
            RsvpStatus::Declined => (
                theme::MOCHA_OVERLAY0,
                theme::MOCHA_MANTLE,
                theme::MOCHA_OVERLAY0,
            ),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_event_card(
    buf: &mut Buffer,
    layout: &DayEventLayout,
    ev: &CalendarEvent,
    is_selected: bool,
    is_moving_source: bool,
    is_conflict: bool,
    is_day_view: bool,
    cursor_visible: bool,
    body_top: u16,
    body_h: u16,
    scroll_row: u16,
) {
    let view_bottom = scroll_row + body_h;
    if layout.bottom_row <= scroll_row || layout.top_row >= view_bottom {
        return;
    }

    let (fg, bg, accent) = if is_moving_source {
        (
            theme::MOCHA_MAUVE,
            theme::MOCHA_SURFACE1,
            theme::MOCHA_MAUVE,
        )
    } else {
        card_palette(ev, is_selected)
    };
    // Fill blank background cells WITHOUT CROSSED_OUT so declined cards don't render stray lines
    let fill_style = Style::default().fg(fg).bg(bg);
    let mut base_text_style = fill_style;
    if is_selected || is_moving_source {
        base_text_style = base_text_style.add_modifier(Modifier::BOLD);
    }
    if ev.self_rsvp == RsvpStatus::Declined && !is_selected {
        base_text_style = base_text_style.add_modifier(Modifier::CROSSED_OUT);
    }

    // 1px topline: apply Modifier::UNDERLINED on the row directly above `top_row` when on-screen
    // (visually separates stacked adjacent cards without consuming an extra row).
    if layout.top_row > scroll_row && layout.top_row < view_bottom {
        let above_y = body_top + (layout.top_row - scroll_row - 1);
        for x in layout.x..layout.x + layout.width {
            let cell = &mut buf[(x, above_y)];
            if cell.underline_color == Color::Reset {
                cell.modifier.insert(Modifier::UNDERLINED);
            }
        }
    }

    // Fill card background + left accent border `▏`
    let vis_top = layout.top_row.max(scroll_row);
    let vis_bottom = layout.bottom_row.min(view_bottom);
    for gr in vis_top..vis_bottom {
        let sy = body_top + (gr - scroll_row);
        let (rx, rw) = if layout.extends_under_peers && gr >= layout.peer_clear_row {
            (layout.full_avail_x, layout.full_avail_width)
        } else {
            (layout.x, layout.width)
        };
        for x in rx..rx + rw {
            let cell = &mut buf[(x, sy)];
            cell.reset();
            cell.set_symbol(" ").set_style(fill_style);
        }
        buf[(rx, sy)]
            .set_symbol("▏")
            .set_style(Style::default().fg(accent).bg(bg));
    }

    // Build card text lines constrained by `wrap_w` and occlusion-aware `wrap_h`.
    let wrap_w = usize::from(layout.width.saturating_sub(1));
    if wrap_w == 0 {
        return;
    }
    let wrap_h = if is_selected {
        usize::from(layout.height)
    } else {
        usize::from(layout.visible_text_rows)
    };

    // Trailing badges on title line: recurring, Meet, conflict
    let mut badges = String::new();
    if ev.is_recurring() {
        badges.push(' ');
        badges.push_str(icons::RECURRING);
    }
    if ev.hangout_link.is_some() {
        badges.push(' ');
        badges.push_str(icons::MEET);
    }
    if is_conflict {
        badges.push(' ');
        badges.push_str(icons::WARN);
    }

    let badge_w = badges.width();

    // Line 0 prefix: `▶ ` (or `  ` blinked) for selected card; RSVP / type icon for non-selected
    let (prefix_str, prefix_style) = if is_moving_source {
        ("⇄ ".to_string(), base_text_style)
    } else if is_selected {
        let cur = if cursor_visible { "▶ " } else { "  " };
        (cur.to_string(), base_text_style)
    } else {
        match ev.event_type.as_str() {
            "focusTime" => (
                format!("{} ", icons::FOCUS),
                Style::default().fg(theme::MOCHA_TEAL).bg(bg),
            ),
            "outOfOffice" => (
                format!("{} ", icons::OOO),
                Style::default().fg(theme::MOCHA_MAROON).bg(bg),
            ),
            _ => {
                let (sym, col) = match ev.self_rsvp {
                    RsvpStatus::Accepted => (icons::CHECK, theme::MOCHA_GREEN),
                    RsvpStatus::Tentative => (icons::QUESTION, theme::MOCHA_PEACH),
                    RsvpStatus::Declined => (icons::CROSS, theme::MOCHA_OVERLAY0),
                    RsvpStatus::NeedsAction => (icons::NEEDS_ACTION, theme::MOCHA_YELLOW),
                };
                (format!("{sym} "), Style::default().fg(col).bg(bg))
            }
        }
    };

    let mut card_lines: Vec<Line<'static>> = Vec::new();

    // Line 0: Prefix + Title + trailing badges
    let prefix_w = prefix_str.width();
    let title_budget = wrap_w.saturating_sub(prefix_w + badge_w);
    let title_text = truncate_display(&ev.summary, title_budget.max(1));
    let mut row0_spans = Vec::new();
    if wrap_w > prefix_w {
        row0_spans.push(Span::styled(prefix_str, prefix_style));
    }
    row0_spans.push(Span::styled(title_text, base_text_style));
    if !badges.is_empty() && wrap_w > prefix_w + badge_w + 2 {
        let badge_color = if is_selected {
            theme::MOCHA_CRUST
        } else if is_conflict {
            theme::MOCHA_RED
        } else {
            accent
        };
        row0_spans.push(Span::styled(
            badges,
            Style::default().fg(badge_color).bg(bg),
        ));
    }
    card_lines.push(Line::from(row0_spans));

    let meta_style = Style::default()
        .fg(if is_selected {
            theme::MOCHA_CRUST
        } else {
            theme::MOCHA_SUBTEXT0
        })
        .bg(bg);

    // Rich full-width cards (Day view or wide column):
    // wrap_w >= 36 shows time range + optional secondary TZ
    // wrap_w >= 44 && wrap_h >= 2 shows metadata + description preview
    if wrap_h >= 2 {
        if wrap_w >= 36 {
            let mut time_line = ev.time_range_display();
            if let Some(sec) = ev.secondary_time_range_display() {
                time_line.push_str(&format!(" ({sec})"));
            }
            if is_day_view && wrap_w >= 44 {
                if let Some(loc) = ev.display_location() {
                    time_line.push_str(&format!(" · {} {loc}", icons::PIN));
                }
            }
            card_lines.push(Line::from(Span::styled(
                truncate_display(&time_line, wrap_w),
                meta_style,
            )));
        } else {
            // Compact card second line: start–end time
            card_lines.push(Line::from(Span::styled(
                truncate_display(&ev.time_range_display(), wrap_w),
                meta_style,
            )));
        }
    }

    if wrap_h >= 3 && wrap_w >= 44 {
        let mut meta_parts = Vec::new();
        if !is_day_view {
            if let Some(loc) = ev.display_location() {
                meta_parts.push(format!("{} {loc}", icons::PIN));
            }
        }
        if let Some(att_sum) = ev.attendee_acceptance_summary() {
            meta_parts.push(format!("{} {att_sum}", icons::USERS));
        }
        if let Some(meet) = ev.short_meet_label() {
            meta_parts.push(format!("{} {meet}", icons::MEET));
        }
        if !meta_parts.is_empty() {
            card_lines.push(Line::from(Span::styled(
                truncate_display(&meta_parts.join(" · "), wrap_w),
                meta_style,
            )));
        }
    }

    if wrap_h >= 4 && wrap_w >= 44 {
        if let Some(ref desc) = ev.description {
            let remaining = wrap_h.saturating_sub(card_lines.len());
            for line in desc
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(remaining)
            {
                card_lines.push(Line::from(Span::styled(
                    truncate_display(line.trim(), wrap_w),
                    meta_style,
                )));
            }
        }
    }

    // Paint lines inside the visible portion of the card
    let text_x = layout.x + 1;
    let text_w = layout.width.saturating_sub(1);
    for (idx, line) in card_lines.iter().take(wrap_h).enumerate() {
        let gr = layout.top_row + idx as u16;
        if gr < scroll_row || gr >= view_bottom {
            continue;
        }
        let sy = body_top + (gr - scroll_row);
        buf.set_line(text_x, sy, line, text_w);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_move_slot(
    buf: &mut Buffer,
    slot: &CandidateSlot,
    is_cursor: bool,
    moving_summary: &str,
    col_x: u16,
    col_w: u16,
    rows_per_hour: u16,
    body_top: u16,
    body_h: u16,
    scroll_row: u16,
) {
    if col_w < 4 || rows_per_hour == 0 {
        return;
    }
    let total_rows = 24u16.saturating_mul(rows_per_hour);
    let top_row = ((u32::from(rows_per_hour) * slot.start_mins) / 60) as u16;
    let raw_bottom = (u32::from(rows_per_hour) * slot.end_mins).div_ceil(60) as u16;
    let top_row = top_row.min(total_rows.saturating_sub(1));
    let bottom_row = raw_bottom.max(top_row + 1).min(total_rows);
    let view_bottom = scroll_row + body_h;
    if bottom_row <= scroll_row || top_row >= view_bottom {
        return;
    }

    let range_str = format!(
        "{:02}:{:02}–{:02}:{:02}",
        slot.start_mins / 60,
        slot.start_mins % 60,
        (slot.end_mins / 60) % 24,
        slot.end_mins % 60
    );
    let start_str = format!("{:02}:{:02}", slot.start_mins / 60, slot.start_mins % 60);

    let vis_top = top_row.max(scroll_row);
    let vis_bottom = bottom_row.min(view_bottom);

    if is_cursor {
        let style = Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_GREEN)
            .add_modifier(Modifier::BOLD);
        for gr in vis_top..vis_bottom {
            let sy = body_top + (gr - scroll_row);
            for x in col_x..col_x + col_w {
                buf[(x, sy)].set_symbol(" ").set_style(style);
            }
        }
        if top_row >= scroll_row && top_row < view_bottom {
            let sy = body_top + (top_row - scroll_row);
            let label = match slot.shortcut {
                Some(n) => format!(" ▶ [{n}] {range_str}"),
                None => format!(" ▶ {range_str}"),
            };
            buf.set_line(
                col_x,
                sy,
                &Line::from(Span::styled(
                    truncate_display(&label, usize::from(col_w)),
                    style,
                )),
                col_w,
            );
        }
        if top_row + 1 >= scroll_row && top_row + 1 < vis_bottom {
            let sy = body_top + (top_row + 1 - scroll_row);
            let sub = format!("   {moving_summary}");
            buf.set_line(
                col_x,
                sy,
                &Line::from(Span::styled(
                    truncate_display(&sub, usize::from(col_w)),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_GREEN),
                )),
                col_w,
            );
        }
    } else if let Some(n) = slot.shortcut {
        let bar_style = Style::default().fg(theme::MOCHA_GREEN);
        for gr in vis_top..vis_bottom {
            let sy = body_top + (gr - scroll_row);
            buf[(col_x, sy)].set_symbol("┃").set_style(bar_style);
        }
        if top_row >= scroll_row && top_row < view_bottom {
            let sy = body_top + (top_row - scroll_row);
            let line = Line::from(vec![
                Span::styled("┃", bar_style),
                Span::styled(
                    format!(" {n} "),
                    Style::default()
                        .fg(theme::MOCHA_CRUST)
                        .bg(theme::MOCHA_GREEN)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {range_str}"),
                    Style::default().fg(theme::MOCHA_GREEN),
                ),
            ]);
            buf.set_line(col_x, sy, &line, col_w);
        }
    } else {
        let bar_style = Style::default().fg(theme::MOCHA_TEAL);
        for gr in vis_top..vis_bottom {
            let sy = body_top + (gr - scroll_row);
            buf[(col_x, sy)].set_symbol("┊").set_style(bar_style);
        }
        if top_row >= scroll_row && top_row < view_bottom {
            let sy = body_top + (top_row - scroll_row);
            let line = Line::from(vec![
                Span::styled("┊", bar_style),
                Span::styled(
                    format!(" {start_str}"),
                    Style::default().fg(theme::MOCHA_OVERLAY1),
                ),
            ]);
            buf.set_line(col_x, sy, &line, col_w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::set_active_tz;

    fn make_timed(id: &str, start: &str, end: &str, rsvp: RsvpStatus) -> CalendarEvent {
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
    fn layout_day_events_cascades_splits_peers_and_clamps_occlusion() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        let date = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();

        // Two same-start peers at 10:00 (long 2h, short 1h) + a cascading event at 10:30
        let ev_long = make_timed(
            "a_long",
            "2026-07-15T10:00:00-07:00",
            "2026-07-15T12:00:00-07:00",
            RsvpStatus::Accepted,
        );
        let ev_short = make_timed(
            "b_short",
            "2026-07-15T10:00:00-07:00",
            "2026-07-15T11:00:00-07:00",
            RsvpStatus::Accepted,
        );
        let ev_nested = make_timed(
            "c_nested",
            "2026-07-15T10:30:00-07:00",
            "2026-07-15T11:30:00-07:00",
            RsvpStatus::Accepted,
        );
        let ev_declined = make_timed(
            "0_declined",
            "2026-07-15T10:00:00-07:00",
            "2026-07-15T11:00:00-07:00",
            RsvpStatus::Declined,
        );

        let refs = vec![&ev_short, &ev_declined, &ev_nested, &ev_long];
        let layouts = layout_day_events(&refs, date, 10, 24, 4);
        assert_eq!(layouts.len(), 4);

        // Order: a_long (10:00-12:00 accepted), b_short (10:00-11:00 accepted),
        // 0_declined (10:00-11:00 declined), c_nested (10:30-11:30 cascade_depth 1)
        assert_eq!(layouts[0].event_id, "a_long");
        assert_eq!(layouts[1].event_id, "b_short");
        assert_eq!(layouts[2].event_id, "0_declined");
        assert_eq!(layouts[3].event_id, "c_nested");

        // Same-start peers share depth 0 and split width (24 / 3 = 8 each)
        assert_eq!(layouts[0].cascade_depth, 0);
        assert_eq!(layouts[0].peer_count, 3);
        assert_eq!(layouts[0].width, 8);
        assert_eq!(layouts[1].x, 18);
        assert_eq!(layouts[2].x, 26);

        // a_long extends under shorter peers below row 44 (11:00 * 4)
        assert!(layouts[0].extends_under_peers);
        assert_eq!(layouts[0].peer_clear_row, 44);

        // c_nested cascades at depth 1 (indent = 2 because col_w >= 16)
        assert_eq!(layouts[3].cascade_depth, 1);
        assert_eq!(layouts[3].x, 12);
        assert_eq!(layouts[3].width, 22);

        // a_long's visible text rows are clamped by c_nested starting at 10:30 (row 42 vs row 40 -> 2 rows)
        assert_eq!(layouts[0].visible_text_rows, 2);
    }

    #[test]
    fn week_grid_preserves_cards_under_now_line_dedupes_sec_tz_and_skips_declined_blank_strike() {
        let _tz_lock = crate::models::tz_test_guard();
        set_active_tz(chrono_tz::America::Los_Angeles);
        crate::models::set_secondary_tz(Some(chrono_tz::Asia::Tokyo));

        let now = now_local();
        let today = now.date_naive();
        let start_hr = now.hour().saturating_sub(1);
        let end_hr = (now.hour() + 1).min(23);
        let offset = now.format("%:z").to_string();

        // Declined multi-hour event overlapping current hour on today
        let declined = make_timed(
            "dec_now",
            &format!("{}T{:02}:00:00{offset}", today.format("%Y-%m-%d"), start_hr),
            &format!(
                "{}T{:02}:59:00{offset}",
                today.format("%Y-%m-%d"),
                end_hr.max(start_hr + 1).min(23)
            ),
            RsvpStatus::Declined,
        );
        let events = vec![&declined];
        let conflicts = HashMap::new();
        let wh = WorkingHoursSchedule::default();

        let area = Rect::new(0, 0, 110, 26);
        let mut buf = Buffer::empty(area);
        let scroll_row = (start_hr as u16).saturating_mul(4);
        render_week_grid(
            area,
            &mut buf,
            &WeekGridProps {
                view: CalendarView::Day,
                selected_date: today,
                seven_day_mode: false,
                rows_per_hour: 4,
                scroll_row,
                events: &events,
                selected_event_id: None,
                working_hours: &wh,
                conflicting_by_date: &conflicts,
                move_overlay: None,
                cursor_visible: true,
            },
        );

        // 1. Secondary TZ gutter is on the left (cols 0..7) with │ divider at col 7
        assert_eq!(buf[(7, 0)].symbol(), "│");
        let sec_gutter_text: String = (2..area.height)
            .map(|y| (0..7).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let plus_one_count = sec_gutter_text.matches("+1").count();
        assert!(
            plus_one_count <= 1,
            "expected +1 rollover at most once in consecutive hours, got {plus_one_count}:\n{sec_gutter_text}"
        );

        // 2. Inside the declined card (bg != Color::Reset), blank cells must NOT have CROSSED_OUT
        //    and must NOT be overwritten with '═' or '─' by the now-line.
        let mut saw_card_blank = false;
        for y in 2..area.height {
            for x in 16..area.width {
                let cell = &buf[(x, y)];
                if cell.bg == theme::MOCHA_MANTLE {
                    assert_ne!(cell.symbol(), "═", "now-line must not overwrite card cells");
                    assert_ne!(cell.symbol(), "─", "now-line must not overwrite card cells");
                    if cell.symbol() == " " {
                        saw_card_blank = true;
                        assert!(
                            !cell.modifier.contains(Modifier::CROSSED_OUT),
                            "declined card blank padding cell should not have CROSSED_OUT"
                        );
                    }
                }
            }
        }
        assert!(
            saw_card_blank,
            "expected to inspect declined card padding cells"
        );

        crate::models::set_secondary_tz(None);
    }
}
