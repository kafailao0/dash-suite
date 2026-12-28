//! Year 12-month responsive heatmap grid renderer (4×3, 3×4, or 2×6).

use chrono::{Datelike, NaiveDate, Weekday};
use dash_ui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::config::icons;
use crate::models::{month_grid_weeks, now_local, YearDaySummary};

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Compute responsive `(grid_cols, grid_rows)` for Year 12-month heatmap layout.
pub fn year_grid_dimensions(width: u16) -> (usize, usize) {
    if width >= 92 {
        (4, 3)
    } else if width >= 70 {
        (3, 4)
    } else {
        (2, 6)
    }
}

/// Compute heatmap style for a single day cell following spec priority:
/// 1. Selected date: CRUST on BLUE BOLD
/// 2. Today: CRUST on PEACH BOLD
/// 3. has_ooo: MAROON on SURFACE1 BOLD
/// 4. event_count >= 5: MAUVE on SURFACE0 BOLD
/// 5. event_count >= 3: SAPPHIRE BOLD
/// 6. event_count >= 1: TEAL BOLD
/// 7. Weekend (0 events): OVERLAY0
/// 8. Weekday (0 events): SUBTEXT0
pub fn year_day_cell_style(
    date: NaiveDate,
    selected_date: NaiveDate,
    today: NaiveDate,
    summary: &YearDaySummary,
) -> Style {
    if date == selected_date {
        return Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_BLUE)
            .add_modifier(Modifier::BOLD);
    }
    if date == today {
        return Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_PEACH)
            .add_modifier(Modifier::BOLD);
    }
    if summary.has_ooo {
        return Style::default()
            .fg(theme::MOCHA_MAROON)
            .bg(theme::MOCHA_SURFACE1)
            .add_modifier(Modifier::BOLD);
    }
    if summary.event_count >= 5 {
        return Style::default()
            .fg(theme::MOCHA_MAUVE)
            .bg(theme::MOCHA_SURFACE0)
            .add_modifier(Modifier::BOLD);
    }
    if summary.event_count >= 3 {
        return Style::default()
            .fg(theme::MOCHA_SAPPHIRE)
            .add_modifier(Modifier::BOLD);
    }
    if summary.event_count >= 1 {
        return Style::default()
            .fg(theme::MOCHA_TEAL)
            .add_modifier(Modifier::BOLD);
    }
    if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
        Style::default().fg(theme::MOCHA_OVERLAY0)
    } else {
        Style::default().fg(theme::MOCHA_SUBTEXT0)
    }
}

/// Render the Year 12-month heatmap view into `area`.
pub fn render_year_grid<F>(
    area: Rect,
    buf: &mut Buffer,
    selected_date: NaiveDate,
    loading_year: bool,
    spinner_tick: usize,
    summary_for_date: F,
) where
    F: Fn(NaiveDate) -> YearDaySummary,
{
    if area.width < 24 || area.height < 10 {
        return;
    }

    // Clear area with transparent base style
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(theme::base_style());
        }
    }

    let today = now_local().date_naive();
    let year = selected_date.year();
    let (grid_cols, grid_rows) = year_grid_dimensions(area.width);
    let tile_w: u16 = 22;
    let tile_h: u16 = 8;

    let show_legend = usize::from(area.height) > grid_rows * usize::from(tile_h);
    let grid_area_h = if show_legend {
        area.height.saturating_sub(1)
    } else {
        area.height
    };

    let raw_col_gap = if grid_cols > 1 {
        area.width.saturating_sub(tile_w * grid_cols as u16) / (grid_cols as u16 - 1)
    } else {
        0
    };
    let col_gap = if grid_cols > 1 {
        raw_col_gap.clamp(2, 6)
    } else {
        0
    };
    // Shrink gap if terminal is slightly tight (e.g. 2 cols in 45 cols)
    let col_gap = if grid_cols > 1
        && tile_w * grid_cols as u16 + col_gap * (grid_cols as u16 - 1) > area.width
    {
        area.width.saturating_sub(tile_w * grid_cols as u16) / (grid_cols as u16 - 1)
    } else {
        col_gap
    };

    let total_grid_w = tile_w * grid_cols as u16 + col_gap * (grid_cols.saturating_sub(1) as u16);
    let start_x = area.x + area.width.saturating_sub(total_grid_w) / 2;

    let raw_row_gap = if grid_rows > 1 {
        grid_area_h.saturating_sub(tile_h * grid_rows as u16) / (grid_rows as u16 - 1)
    } else {
        0
    };
    let row_gap = raw_row_gap.min(2);
    let total_grid_h = tile_h * grid_rows as u16 + row_gap * (grid_rows.saturating_sub(1) as u16);
    let start_y = area.y + grid_area_h.saturating_sub(total_grid_h) / 2;

    for m in 1u32..=12 {
        let idx = (m - 1) as usize;
        let gr = idx / grid_cols;
        let gc = idx % grid_cols;

        let tx = start_x + (gc as u16) * (tile_w + col_gap);
        let ty = start_y + (gr as u16) * (tile_h + row_gap);
        if tx >= area.x + area.width || ty >= area.y + grid_area_h {
            continue;
        }
        let clipped_w = tile_w.min((area.x + area.width).saturating_sub(tx));
        let clipped_h = tile_h.min((area.y + grid_area_h).saturating_sub(ty));

        render_month_tile(
            Rect::new(tx, ty, clipped_w, clipped_h),
            buf,
            year,
            m,
            selected_date,
            today,
            &summary_for_date,
        );
    }

    if show_legend {
        let legend_y = area.y + area.height - 1;
        render_year_legend(
            Rect::new(area.x, legend_y, area.width, 1),
            buf,
            year,
            loading_year,
            spinner_tick,
        );
    }
}

fn render_month_tile<F>(
    rect: Rect,
    buf: &mut Buffer,
    year: i32,
    month: u32,
    selected_date: NaiveDate,
    today: NaiveDate,
    summary_for_date: &F,
) where
    F: Fn(NaiveDate) -> YearDaySummary,
{
    if rect.width < 14 || rect.height < 2 {
        return;
    }

    // Row 0: Month title
    let title = MONTH_NAMES[(month - 1) as usize];
    let title_style = if selected_date.year() == year && selected_date.month() == month {
        Style::default()
            .fg(theme::MOCHA_BLUE)
            .add_modifier(Modifier::BOLD)
    } else if today.year() == year && today.month() == month {
        Style::default()
            .fg(theme::MOCHA_PEACH)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(theme::MOCHA_TEXT)
            .add_modifier(Modifier::BOLD)
    };
    let pad = usize::from(rect.width).saturating_sub(title.width()) / 2;
    buf.set_line(
        rect.x + pad as u16,
        rect.y,
        &Line::from(Span::styled(title, title_style)),
        rect.width.saturating_sub(pad as u16),
    );

    // Row 1: Weekday headers ` Su Mo Tu We Th Fr Sa`
    buf.set_line(
        rect.x,
        rect.y + 1,
        &Line::from(Span::styled(
            " Su Mo Tu We Th Fr Sa",
            Style::default().fg(theme::MOCHA_OVERLAY1),
        )),
        rect.width,
    );

    // Rows 2..7: 5–6 weeks
    let weeks = month_grid_weeks(year, month, true);
    for (wi, week) in weeks.iter().take(6).enumerate() {
        let y = rect.y + 2 + wi as u16;
        if y >= rect.y + rect.height {
            break;
        }
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(8);
        spans.push(Span::raw(" "));
        for &d in week {
            if d.month() != month {
                spans.push(Span::raw("   "));
            } else {
                let summary = summary_for_date(d);
                let style = year_day_cell_style(d, selected_date, today, &summary);
                spans.push(Span::styled(format!("{:2}", d.day()), style));
                spans.push(Span::raw(" "));
            }
        }
        buf.set_line(rect.x, y, &Line::from(spans), rect.width);
    }
}

fn render_year_legend(
    area: Rect,
    buf: &mut Buffer,
    year: i32,
    loading_year: bool,
    spinner_tick: usize,
) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    if loading_year {
        spans.push(Span::styled(
            format!(
                "{} Loading {year} overview...  ·  ",
                icons::spinner_frame(spinner_tick)
            ),
            Style::default()
                .fg(theme::MOCHA_TEAL)
                .add_modifier(Modifier::BOLD),
        ));
    }

    spans.push(Span::styled("Heatmap: ", theme::muted_style()));
    spans.push(Span::styled(
        " 0 ",
        Style::default().fg(theme::MOCHA_SUBTEXT0),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        " 1–2 ",
        Style::default()
            .fg(theme::MOCHA_TEAL)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        " 3–4 ",
        Style::default()
            .fg(theme::MOCHA_SAPPHIRE)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        " 5+ ",
        Style::default()
            .fg(theme::MOCHA_MAUVE)
            .bg(theme::MOCHA_SURFACE0)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        " OOO ",
        Style::default()
            .fg(theme::MOCHA_MAROON)
            .bg(theme::MOCHA_SURFACE1)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        " Today ",
        Style::default()
            .fg(theme::MOCHA_CRUST)
            .bg(theme::MOCHA_PEACH)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        "    {/} Month · </> Year · [/] Events · Enter Month",
        theme::dim_style(),
    ));

    let line = Line::from(spans);
    let lw = line.width() as u16;
    let x = area.x + area.width.saturating_sub(lw) / 2;
    buf.set_line(x, area.y, &line, area.width.saturating_sub(x - area.x));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn year_grid_dimensions_and_heatmap_priority() {
        assert_eq!(year_grid_dimensions(120), (4, 3));
        assert_eq!(year_grid_dimensions(92), (4, 3));
        assert_eq!(year_grid_dimensions(80), (3, 4));
        assert_eq!(year_grid_dimensions(60), (2, 6));

        let d = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(); // Wednesday
        let sat = NaiveDate::from_ymd_opt(2026, 7, 18).unwrap();
        let other = NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();

        let empty = YearDaySummary::default();
        let one = YearDaySummary {
            event_count: 1,
            ..Default::default()
        };
        let three = YearDaySummary {
            event_count: 3,
            ..Default::default()
        };
        let five = YearDaySummary {
            event_count: 5,
            ..Default::default()
        };
        let ooo = YearDaySummary {
            event_count: 5,
            has_ooo: true,
            ..Default::default()
        };

        assert_eq!(
            year_day_cell_style(d, d, other, &empty).bg,
            Some(theme::MOCHA_BLUE)
        );
        assert_eq!(
            year_day_cell_style(d, other, d, &empty).bg,
            Some(theme::MOCHA_PEACH)
        );
        assert_eq!(
            year_day_cell_style(d, other, other, &ooo).fg,
            Some(theme::MOCHA_MAROON)
        );
        assert_eq!(
            year_day_cell_style(d, other, other, &five).fg,
            Some(theme::MOCHA_MAUVE)
        );
        assert_eq!(
            year_day_cell_style(d, other, other, &three).fg,
            Some(theme::MOCHA_SAPPHIRE)
        );
        assert_eq!(
            year_day_cell_style(d, other, other, &one).fg,
            Some(theme::MOCHA_TEAL)
        );
        assert_eq!(
            year_day_cell_style(sat, other, other, &empty).fg,
            Some(theme::MOCHA_OVERLAY0)
        );
        assert_eq!(
            year_day_cell_style(d, other, other, &empty).fg,
            Some(theme::MOCHA_SUBTEXT0)
        );
    }
}
