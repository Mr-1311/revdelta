//! The Stats tab's charts, each in a card: the commit calendar, the lines
//! changed over time and the punch card are NSH plots (`Cell`, `Area` and
//! `Line`, `Dot`); the top authors, the hotspots and the file types are
//! bar lists drawn with views. Each is drawn once per summary.

use std::rc::Rc;
use std::sync::Arc;

use chrono::{Datelike, NaiveDate};
use nsh_base::plot::{
    AreaY0, BandScale, ColorScale, Curve, OrdinalScale, RadiusScale, Scale, TickFormat,
    TooltipPlacement, area, cell, dot, grid, line, plot, plot_axis,
};
use nsh_core::element::{RowAccessor, RowText, Rows};
use nsh_core::prelude::*;

use super::kit::{bare_line, c, row_icon, tip, tok};
use super::state::{Tab, Ws};
use super::stats_panel::{compact, grouped, plural};
use crate::app::Shown;
use crate::git;
use crate::git::stats::{Summary, Unit};

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn month_name(date: NaiveDate) -> &'static str {
    MONTHS[date.month0() as usize]
}

// --- Colors ------------------------------------------------------------------

/// The calendar's five steps, from no commits to the most: one hue (the
/// app's blue), light to dark on a light card and dark to light on a dark
/// one, each mode its own steps.
const LEVELS: [AdaptiveColor; 5] = [
    AdaptiveColor::rgb(0xebeef3, 0x262a33),
    AdaptiveColor::rgb(0xc2d8f8, 0x1c3a6b),
    AdaptiveColor::rgb(0x86b4f2, 0x2958a8),
    AdaptiveColor::rgb(0x3d7fe6, 0x4a87f0),
    AdaptiveColor::rgb(0x1d4fae, 0x9cc1ff),
];

/// The step of a day with `count` commits, the busiest day having `max`.
fn level(count: u32, max: u32) -> usize {
    if count == 0 || max == 0 {
        return 0;
    }
    (((count as f64 / max as f64) * 4.0).ceil() as usize).clamp(1, 4)
}

/// The categorical hues of the file types, in a fixed order (the data-viz
/// reference palette's, each mode its own step); `Other` is gray.
const KIND_COLORS: [AdaptiveColor; 8] = [
    AdaptiveColor::rgb(0x2a78d6, 0x3987e5),
    AdaptiveColor::rgb(0xeb6834, 0xd95926),
    AdaptiveColor::rgb(0x1baf7a, 0x199e70),
    AdaptiveColor::rgb(0xeda100, 0xc98500),
    AdaptiveColor::rgb(0xe87ba4, 0xd55181),
    AdaptiveColor::rgb(0x008300, 0x0ca30c),
    AdaptiveColor::rgb(0x6250d6, 0x9085e9),
    AdaptiveColor::rgb(0xe34948, 0xe66767),
];
const OTHER: AdaptiveColor = AdaptiveColor::rgb(0xb4b8c0, 0x5a606b);

/// The one series color of single-series charts.
fn series() -> AdaptiveColor {
    KIND_COLORS[0]
}

/// Two cards side by side, one above the other when the pane is narrow.
pub(super) fn two_up() -> View {
    view().flex_row().flex_wrap().gap_4().items_stretch()
}

/// A card of a [`two_up`] row: half of it, or all of a narrow one.
pub(super) fn half(card: View) -> View {
    card.flex_grow(1.0).basis(px(380.0))
}

/// A chart's card: a title, a line of detail and the chart.
fn card(
    title: &'static str,
    detail: Option<String>,
    legend: Option<View>,
    body: AnyElement,
) -> View {
    view()
        .min_w(px(0.0))
        .gap_3()
        .p_4()
        .rounded(px(10.0))
        .bg(c("card"))
        .border_1()
        .border_color(c("border"))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap_x_3()
                .gap_y_1()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(160.0))
                        .gap_0p5()
                        .child(
                            text(title)
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c("card-foreground")),
                        )
                        .child(detail.map(|detail| {
                            text(detail).text_xs().text_color(c("muted-foreground"))
                        })),
                )
                .child(legend),
        )
        .child(body)
}

/// A swatch and its name, for a legend.
fn key(color: AdaptiveColor, label: impl Into<SharedString>) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(view().size(px(8.0)).rounded(px(2.0)).bg(color))
        .child(
            text(label.into())
                .text_xs()
                .text_color(c("muted-foreground")),
        )
}

/// The hover's note in a plot.
fn tooltip_box(content: impl Fn() -> SharedString + 'static) -> View {
    view()
        .px_2()
        .py_1()
        .rounded(px(6.0))
        .bg(c("popover"))
        .border_1()
        .border_color(c("border"))
        .shadow_md()
        .pointer_events(PointerEvents::None)
        .child(
            text(content)
                .text_xs()
                .text_color(c("popover-foreground"))
                .whitespace_nowrap(),
        )
}

/// An axis's labels: small and quiet.
fn axis(placement: nsh_base::plot::AxisPlacement) -> nsh_base::plot::PlotAxisElement {
    plot_axis()
        .placement(placement)
        .label_class("text-[10.5px] text-muted-foreground px-1.5")
}

// --- Calendar -------------------------------------------------------------------

/// A band per category of `domain`, with a gap between each.
fn bands(domain: Arc<[SharedString]>) -> BandScale {
    let mut scale = BandScale::default();
    scale.domain = Some(domain);
    scale.padding_inner = Percentage(0.18);
    scale
}

/// Points per week of the calendar at most: a 12-point day and its gap.
const CALENDAR_STEP: f32 = 16.0;

pub(super) fn calendar_card(s: &Summary) -> View {
    let cal = &s.calendar;
    let days: Vec<usize> = (cal.first..=cal.today).collect();
    let count = |i: usize| cal.days[i];
    let max = cal.max;
    let total: u32 = days.iter().map(|&i| count(i)).sum();
    let rows = Rows::from_columns(
        days.len(),
        [(
            "count".into(),
            days.iter().map(|&i| f64::from(count(i))).collect(),
        )],
    );
    let weeks = cal.weeks;
    let (week_of, day_of, level_of) = {
        let days = Rc::new(days.clone());
        let counts: Rc<Vec<u32>> = Rc::new(days.iter().map(|&i| count(i)).collect());
        let d1 = days.clone();
        let d2 = days.clone();
        (
            RowText::from_fn(move |row| SharedString::from((d1[row] / 7).to_string())),
            RowText::from_fn(move |row| SharedString::from((d2[row] % 7).to_string())),
            RowText::from_fn(move |row| SharedString::from(level(counts[row], max).to_string())),
        )
    };
    // A month's label over the first week that starts in it, unless too
    // close to the one before.
    let mut months: Vec<f64> = Vec::new();
    let mut last_label: Option<usize> = None;
    for week in 0..weeks {
        let monday = cal.date(week * 7);
        let starts = week == 0 && cal.date(cal.first).day() <= 7 || monday.day() <= 7 && week > 0;
        if starts && last_label.is_none_or(|w| week - w >= 3) && weeks - week >= 2 {
            months.push(week as f64);
            last_label = Some(week);
        }
    }
    let label_dates: Rc<Vec<NaiveDate>> = Rc::new((0..weeks).map(|w| cal.date(w * 7)).collect());
    let month_format = {
        let dates = label_dates.clone();
        TickFormat::from_fn(move |value, _| {
            let week = value.max(0.0) as usize;
            let date = dates.get(week).copied().unwrap_or_default();
            // The week's Monday may be in the month before.
            let date = date + chrono::Days::new(6);
            SharedString::from(month_name(date))
        })
    };
    let hovered = signal(None::<u32>);
    let width = signal(weeks as f32 * CALENDAR_STEP);
    let tip_days = Rc::new(days.clone());
    let tip_counts: Vec<u32> = days.iter().map(|&i| count(i)).collect();
    let start = cal.start;
    let tooltip = tooltip_box(move || {
        let Some(row) = hovered.get() else {
            return SharedString::default();
        };
        let row = row as usize;
        let Some(&day) = tip_days.get(row) else {
            return SharedString::default();
        };
        let date = start + chrono::Days::new(day as u64);
        let n = tip_counts[row];
        SharedString::from(format!(
            "{} on {} {}",
            plural(n.into(), "commit", "commits"),
            WEEKDAYS[day % 7],
            date.format("%Y-%m-%d")
        ))
    });
    let week_domain: Arc<[SharedString]> = (0..weeks)
        .map(|w| SharedString::from(w.to_string()))
        .collect();
    let day_domain: Arc<[SharedString]> =
        (0..7).map(|d| SharedString::from(d.to_string())).collect();
    let chart = plot()
        .data(rows)
        .accessibility_label("Commits per day")
        .x_scale(Scale::Band(bands(week_domain)))
        .y_scale(Scale::Band(bands(day_domain)))
        .color_scale(move || {
            Some(ColorScale::from(OrdinalScale::new(
                ["0", "1", "2", "3", "4"],
                LEVELS.map(color),
            )))
        })
        .tooltip_content(tooltip)
        .tooltip_placement(TooltipPlacement::Pointer)
        .tooltip_offset(px(10.0))
        .on_hover_change(move |index: &Option<u32>| hovered.set(*index))
        .w_full()
        // Square days: as tall as seven of its weeks are wide.
        .h(move || px((width.get() * 7.0 / weeks as f32).max(7.0 * 8.0)))
        .child(
            cell()
                .x(week_of)
                .y(day_of)
                .color(level_of)
                .corner_radii(px(2.5))
                .hover_cell_class("rounded-[3px] outline-1 outline-foreground/60"),
        )
        .child(
            axis(nsh_base::plot::AxisPlacement::Left)
                .tick_values(vec![0.0, 2.0, 4.0])
                .format(TickFormat::from_fn(|value, _| {
                    SharedString::from(WEEKDAYS[(value.max(0.0) as usize).min(6)])
                })),
        )
        .child(
            axis(nsh_base::plot::AxisPlacement::Top)
                .tick_values(months)
                .format(month_format),
        );
    let legend = view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(
            text("Less")
                .text_size(px(10.5))
                .text_color(c("muted-foreground"))
                .mr_0p5(),
        )
        .children(LEVELS.map(|shade| view().size(px(10.0)).rounded(px(2.5)).bg(shade)))
        .child(
            text("More")
                .text_size(px(10.5))
                .text_color(c("muted-foreground"))
                .ml_0p5(),
        );
    let busiest = days
        .iter()
        .copied()
        .max_by_key(|&i| (count(i), i))
        .filter(|&i| count(i) > 0)
        .map(|i| {
            format!(
                " · busiest day {} ({})",
                cal.date(i).format("%Y-%m-%d"),
                count(i)
            )
        })
        .unwrap_or_default();
    let detail = format!(
        "{} from {} to {}{busiest}",
        plural(total.into(), "commit", "commits"),
        cal.date(cal.first).format("%Y-%m-%d"),
        cal.date(cal.today).format("%Y-%m-%d"),
    );
    card(
        "Commit calendar",
        Some(detail),
        Some(legend),
        view()
            .w_full()
            .items_start()
            .child(
                // Room for the weekdays on the left and the months on top.
                view()
                    .w_full()
                    .max_w(px(weeks as f32 * CALENDAR_STEP + 30.0))
                    .pl(px(30.0))
                    .pt(px(18.0))
                    .on_layout(move |bounds: &Bounds<Points>| {
                        width.set((bounds.size.width.0 - 30.0).max(0.0))
                    })
                    .child(chart),
            )
            .test_id("stats-calendar")
            .into_element(),
    )
}

// --- Lines over time -----------------------------------------------------------

pub(super) fn lines_card(s: &Summary) -> View {
    let buckets = s.buckets.clone();
    let n = buckets.len();
    let rows = Rows::from_columns(
        n,
        [
            (
                "added".into(),
                buckets.iter().map(|b| b.added as f64).collect(),
            ),
            (
                "removed".into(),
                buckets.iter().map(|b| -(b.removed as f64)).collect(),
            ),
        ],
    );
    let unit = s.unit;
    let top = buckets.iter().map(|b| b.added).max().unwrap_or(0) as f64;
    let bottom = buckets.iter().map(|b| b.removed).max().unwrap_or(0) as f64;
    let y_domain = match (top, bottom) {
        (0.0, 0.0) => [-1.0, 1.0],
        _ => [-bottom * 1.08, top * 1.08],
    };
    let starts: Rc<Vec<NaiveDate>> = Rc::new(buckets.iter().map(|b| b.start).collect());
    let ticks: Vec<f64> = {
        // About six labels, on whole months for long spans.
        let want = 6usize;
        let step = n.div_ceil(want).max(1);
        (0..n).step_by(step).map(|i| i as f64).collect()
    };
    let span_years = starts
        .first()
        .zip(starts.last())
        .is_some_and(|(a, b)| a.year() != b.year());
    let x_format = {
        let starts = starts.clone();
        TickFormat::from_fn(move |value, _| {
            let Some(date) = starts.get(value.max(0.0) as usize) else {
                return SharedString::default();
            };
            SharedString::from(match (unit, span_years) {
                (Unit::Month, _) => format!("{} {}", month_name(*date), date.year()),
                (Unit::Day, _) => format!("{} {}", month_name(*date), date.day()),
                (Unit::Week, true) => format!(
                    "{} {} ’{:02}",
                    month_name(*date),
                    date.day(),
                    date.year() % 100
                ),
                (Unit::Week, false) => format!("{} {}", month_name(*date), date.day()),
            })
        })
    };
    let hovered = signal(None::<u32>);
    let tooltip = {
        let buckets = buckets.clone();
        tooltip_box(move || {
            let Some(b) = hovered.get().and_then(|i| buckets.get(i as usize)) else {
                return SharedString::default();
            };
            let when = match unit {
                Unit::Day => b.start.format("%Y-%m-%d").to_string(),
                Unit::Week => format!("Week of {}", b.start.format("%Y-%m-%d")),
                Unit::Month => format!("{} {}", month_name(b.start), b.start.year()),
            };
            SharedString::from(format!(
                "{when}  ·  {}  ·  +{}  −{}",
                plural(b.commits.into(), "commit", "commits"),
                grouped(b.added),
                grouped(b.removed)
            ))
        })
    };
    let green = || tok("green");
    let red = || tok("red");
    let chart = plot()
        .data(rows)
        .accessibility_label("Lines added and removed over time")
        // A little room past the highest and lowest weeks, so their lines
        // stay inside the plot.
        .y_scale(Scale::Linear {
            domain: Some(y_domain),
            reverse: false,
        })
        .tooltip_content(tooltip)
        .tooltip_placement(TooltipPlacement::Pointer)
        .tooltip_offset(px(12.0))
        .cross_line_class("w-px bg-border")
        .dot_class("size-2 rounded-full border-2 border-card")
        .on_hover_change(move |index: &Option<u32>| hovered.set(*index))
        .w_full()
        .h(px(200.0))
        .child(
            grid()
                .ticks(4)
                .stroke_color(c("border"))
                .stroke_width(px(1.0)),
        )
        .child(
            area()
                .y1(RowAccessor::key("added"))
                .y0(AreaY0::Value(0.0))
                .curve(Curve::Linear)
                .fill_color(move || green().opacity(0.14))
                .hover_dot_class("hidden"),
        )
        .child(
            area()
                .y1(RowAccessor::key("removed"))
                .y0(AreaY0::Value(0.0))
                .curve(Curve::Linear)
                .fill_color(move || red().opacity(0.14))
                .hover_dot_class("hidden"),
        )
        .child(
            line()
                .y(RowAccessor::key("added"))
                .curve(Curve::Linear)
                .stroke_color(green)
                .stroke_width(px(1.75))
                .hover_dot_style(|s| s.bg(c("green"))),
        )
        .child(
            line()
                .y(RowAccessor::key("removed"))
                .curve(Curve::Linear)
                .stroke_color(red)
                .stroke_width(px(1.75))
                .hover_dot_style(|s| s.bg(c("red"))),
        )
        .child(
            axis(nsh_base::plot::AxisPlacement::Left)
                .ticks(4)
                .format(TickFormat::from_fn(|value, _| {
                    let sign = if value < 0.0 { "−" } else { "" };
                    SharedString::from(format!("{sign}{}", compact(value.abs().round() as u64)))
                })),
        )
        .child(
            axis(nsh_base::plot::AxisPlacement::Bottom)
                .tick_values(ticks)
                .format(x_format),
        );
    let legend = view()
        .flex_row()
        .gap_3()
        .child(key(tok("green"), "Added"))
        .child(key(tok("red"), "Removed"));
    let detail = format!(
        "{} by the {}  ·  +{}  −{}",
        plural(s.commits.into(), "commit", "commits"),
        match unit {
            Unit::Day => "day",
            Unit::Week => "week",
            Unit::Month => "month",
        },
        grouped(s.added),
        grouped(s.removed)
    );
    card(
        "Lines changed",
        Some(detail),
        Some(legend),
        view()
            .w_full()
            .pl(px(44.0))
            .pb(px(20.0))
            .pt_1()
            .child(chart)
            .test_id("stats-lines")
            .into_element(),
    )
}

// --- Punch card -----------------------------------------------------------------

pub(super) fn punch_card(s: &Summary) -> View {
    let punch = s.punch.clone();
    let max = punch.iter().copied().max().unwrap_or(0);
    let rows = Rows::from_columns(
        punch.len(),
        [(
            "count".into(),
            punch
                .iter()
                .map(|&n| if n == 0 { f64::NAN } else { f64::from(n) })
                .collect(),
        )],
    );
    let hovered = signal(None::<u32>);
    let tooltip = {
        let punch = punch.clone();
        tooltip_box(move || {
            let Some(i) = hovered.get().map(|i| i as usize) else {
                return SharedString::default();
            };
            let (day, hour) = (i / 24, i % 24);
            SharedString::from(format!(
                "{} {:02}:00–{:02}:59  ·  {}",
                WEEKDAYS[day.min(6)],
                hour,
                hour,
                plural(
                    punch.get(i).copied().unwrap_or(0).into(),
                    "commit",
                    "commits"
                )
            ))
        })
    };
    let busiest = punch
        .iter()
        .enumerate()
        .max_by_key(|(i, n)| (**n, usize::MAX - i))
        .filter(|(_, n)| **n > 0)
        .map(|(i, _)| format!("Busiest: {} at {:02}:00", WEEKDAYS[i / 24], i % 24));
    let chart = plot()
        .data(rows)
        .accessibility_label("Commits by weekday and hour")
        .x(RowAccessor::from_fn(|row| (row % 24) as f64))
        .x_scale(Scale::Linear {
            domain: Some([-0.6, 23.6]),
            reverse: false,
        })
        .y_scale(Scale::Linear {
            domain: Some([-0.6, 6.6]),
            reverse: true,
        })
        .tooltip_content(tooltip)
        .tooltip_placement(TooltipPlacement::Pointer)
        .tooltip_offset(px(10.0))
        .on_hover_change(move |index: &Option<u32>| hovered.set(*index))
        .w_full()
        .h(px(196.0))
        .child(
            grid()
                .y(vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0])
                .stroke_color(move || tok("border").opacity(0.7))
                .stroke_width(px(1.0)),
        )
        .child(
            dot()
                .value(RowAccessor::from_fn(|row| (row / 24) as f64))
                .r(nsh_base::plot::DotRadius::Row(RowAccessor::key("count")))
                .r_scale({
                    let mut radii = RadiusScale::default();
                    radii.domain = Some([0.0, f64::from(max.max(1))]);
                    radii.range = [px(1.5), px(7.0)];
                    radii
                })
                .fill_color(series)
                // A ring of the card's color parts dots that touch.
                .stroke_color(c("card"))
                .stroke_width(px(1.5))
                .hit_radius(px(6.0))
                .hover_dot_class("rounded-full outline-2 outline-foreground/50"),
        )
        .child(
            axis(nsh_base::plot::AxisPlacement::Left)
                .tick_values(vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0])
                .format(TickFormat::from_fn(|value, _| {
                    SharedString::from(WEEKDAYS[(value.round().max(0.0) as usize).min(6)])
                })),
        )
        .child(
            axis(nsh_base::plot::AxisPlacement::Bottom)
                .tick_values(vec![0.0, 3.0, 6.0, 9.0, 12.0, 15.0, 18.0, 21.0])
                .format(TickFormat::from_fn(|value, _| {
                    SharedString::from(format!("{:02}", value.round() as i64))
                })),
        );
    card(
        "Punch card",
        Some(format!(
            "Commits by weekday and hour, local time{}",
            busiest.map(|b| format!("  ·  {b}")).unwrap_or_default()
        )),
        None,
        view()
            .w_full()
            .pl(px(34.0))
            .pb(px(20.0))
            .child(chart)
            .test_id("stats-punch")
            .into_element(),
    )
}

// --- Bar lists ------------------------------------------------------------------

/// A thin bar `share` (0 to 1) of its track, in `fill`.
fn bar(share: f64, fill: impl Fn() -> AdaptiveColor + 'static) -> View {
    view()
        .w_full()
        .h(px(6.0))
        .rounded_full()
        .bg(move || tok("muted"))
        .child(
            view()
                .h_full()
                .w(relative(share.clamp(0.0, 1.0) as f32))
                .min_w(px(3.0))
                .rounded_full()
                .bg(fill),
        )
}

/// A row of a bar list: a leading part, a figure at the end, and the bar
/// under them.
fn bar_row(lead: impl IntoElement, figure: impl IntoElement, under: View) -> View {
    view()
        .gap(px(5.0))
        .py(px(5.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(lead),
                )
                .child(figure),
        )
        .child(under)
}

/// `+added −removed` in the diff colors, small.
fn churn(added: u64, removed: u64) -> View {
    view()
        .flex_row()
        .flex_none()
        .gap_1p5()
        .child(
            text(format!("+{}", compact(added)))
                .text_size(px(11.0))
                .tabular_nums()
                .text_color(c("green")),
        )
        .child(
            text(format!("−{}", compact(removed)))
                .text_size(px(11.0))
                .tabular_nums()
                .text_color(c("red")),
        )
}

fn count_text(value: String) -> Text {
    text(value)
        .flex_none()
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .tabular_nums()
        .text_color(c("card-foreground"))
}

pub(super) fn authors_card(ws: Ws, s: &Summary) -> View {
    let max = s.top_authors.first().map(|a| a.commits).unwrap_or(1).max(1);
    let total = s.commits.max(1);
    let stats = ws.stats;
    let rows = s.top_authors.iter().map(|a| {
        let share = f64::from(a.commits) / f64::from(max);
        let name = a.name.clone();
        let row = bar_row(
            bare_line(a.name.clone())
                .text_size(px(12.5))
                .text_color(c("card-foreground")),
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(churn(a.added, a.removed))
                .child(
                    count_text(grouped(a.commits.into()))
                        .min_w(px(36.0))
                        .text_right(),
                ),
            bar(share, series),
        )
        .cursor(Cursor::Pointer)
        .rounded(px(5.0))
        .px_1p5()
        .mx(px(-6.0))
        .hover(|s| s.bg(c("hover")))
        .on_press(move || {
            let next = if stats.author.get_untracked().as_deref() == Some(name.as_str()) {
                None
            } else {
                Some(name.clone())
            };
            stats.author.set(next);
        });
        tip(
            row,
            format!(
                "{} <{}>\n{} ({:.0}%)  ·  +{}  −{}\nClick to show only theirs",
                a.name,
                a.email,
                plural(a.commits.into(), "commit", "commits"),
                f64::from(a.commits) * 100.0 / f64::from(total),
                grouped(a.added),
                grouped(a.removed)
            ),
        )
    });
    let more = s.authors as usize > s.top_authors.len();
    card(
        "Top authors",
        Some(if more {
            format!(
                "The {} most active of {}",
                s.top_authors.len(),
                grouped(s.authors.into())
            )
        } else {
            "By commits".to_string()
        }),
        None,
        view()
            .children(rows.collect::<Vec<_>>())
            .test_id("stats-authors-list")
            .into_element(),
    )
}

pub(super) fn hotspots_card(ws: Ws, s: &Summary) -> View {
    let max = s.hotspots.first().map(|f| f.commits).unwrap_or(1).max(1);
    let repo = ws
        .stats
        .loaded
        .with_untracked(|l| l.as_ref().map(|l| l.repo.clone()));
    let rows = s.hotspots.iter().map(|f| {
        let share = f64::from(f.commits) / f64::from(max);
        let full = repo.as_ref().map(|repo| ws.join_repo_file(repo, &f.path));
        let exists = ws.is_remote_untracked() || full.as_ref().is_some_and(|p| p.is_file());
        let (dir, name) = match f.path.rfind('/') {
            Some(at) => (
                Some(f.path[..=at].to_string()),
                f.path[at + 1..].to_string(),
            ),
            None => (None, f.path.clone()),
        };
        let lead = view()
            .flex_row()
            .flex_1()
            .min_w(px(0.0))
            .items_center()
            .gap_1p5()
            .child(row_icon(
                super::file_icon(std::path::Path::new(&f.path), false, false),
                c("muted-foreground"),
            ))
            .child(
                bare_line(name)
                    .flex_shrink(0.0)
                    .max_w(relative(0.7))
                    .text_size(px(12.5))
                    .text_color(move || {
                        if exists {
                            tok("card-foreground")
                        } else {
                            tok("muted-foreground")
                        }
                    }),
            )
            .child(dir.map(|dir| {
                bare_line(dir)
                    .text_size(px(11.5))
                    .text_color(c("muted-foreground"))
            }));
        let row = bar_row(
            lead,
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(churn(f.added, f.removed))
                .child(
                    count_text(grouped(f.commits.into()))
                        .min_w(px(30.0))
                        .text_right(),
                ),
            bar(share, series),
        )
        .rounded(px(5.0))
        .px_1p5()
        .mx(px(-6.0));
        let hint = format!(
            "{}\nChanged in {}  ·  +{}  −{}{}",
            f.path,
            plural(f.commits.into(), "commit", "commits"),
            grouped(f.added),
            grouped(f.removed),
            if exists {
                "\nClick to open it"
            } else {
                "\nNo longer in the working tree"
            }
        );
        let row = match full.filter(|_| exists) {
            Some(full) => row
                .cursor(Cursor::Pointer)
                .hover(|s| s.bg(c("hover")))
                .on_press(move || {
                    ws.set_tab(Tab::Files);
                    ws.open(Shown::File(full.clone()));
                }),
            None => row,
        };
        tip(row, hint)
    });
    card(
        "Hotspots",
        Some("The files changed in the most commits".into()),
        None,
        view()
            .children(rows.collect::<Vec<_>>())
            .test_id("stats-hotspots")
            .into_element(),
    )
}

pub(super) fn kinds_card(s: &Summary) -> View {
    let total: u64 = s.kinds.iter().map(|k| k.lines).sum();
    let files_total: u64 = s.kinds.iter().map(|k| u64::from(k.files)).sum();
    // By lines; with none (only binary files), by files.
    let by_lines = total > 0;
    let measure = |k: &git::stats::KindRow| {
        if by_lines {
            k.lines as f64
        } else {
            f64::from(k.files)
        }
    };
    let whole = if by_lines {
        total as f64
    } else {
        files_total.max(1) as f64
    };
    let color_of = |i: usize, other: bool| if other { OTHER } else { KIND_COLORS[i % 8] };
    let segments = s
        .kinds
        .iter()
        .enumerate()
        .filter(|(_, k)| measure(k) > 0.0)
        .map(|(i, k)| {
            view()
                .h_full()
                .flex_grow(measure(k) as f32)
                .basis(px(0.0))
                .min_w(px(2.0))
                .bg(color_of(i, k.kind.is_none()))
        });
    let strip = view()
        .flex_row()
        .w_full()
        .h(px(10.0))
        .gap(px(2.0))
        .rounded(px(4.0))
        .overflow_hidden()
        .children(segments.collect::<Vec<_>>());
    let rows = s.kinds.iter().enumerate().map(|(i, k)| {
        let share = measure(k) / whole;
        let name = k.kind.clone().unwrap_or_else(|| "Other".to_string());
        let swatch = view()
            .size(px(9.0))
            .rounded(px(2.5))
            .bg(color_of(i, k.kind.is_none()));
        let figure = view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                text(if by_lines {
                    format!("{} lines", compact(k.lines))
                } else {
                    plural(k.files.into(), "file", "files")
                })
                .text_size(px(11.0))
                .tabular_nums()
                .text_color(c("muted-foreground")),
            )
            .child(
                count_text(format!("{:.1}%", share * 100.0))
                    .min_w(px(44.0))
                    .text_right(),
            );
        tip(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .py(px(5.0))
                .child(swatch)
                .child(
                    bare_line(name.clone())
                        .flex_1()
                        .text_size(px(12.5))
                        .font_family(super::kit::mono())
                        .text_color(c("card-foreground")),
                )
                .child(figure),
            format!(
                "{name}: {} lines changed in {}",
                grouped(k.lines),
                plural(k.files.into(), "file", "files")
            ),
        )
    });
    card(
        "File types",
        Some(if by_lines {
            "Share of the lines changed, by extension".to_string()
        } else {
            "Share of the files changed, by extension".to_string()
        }),
        None,
        view()
            .gap_2()
            .child(strip)
            .child(view().children(rows.collect::<Vec<_>>()))
            .test_id("stats-kinds")
            .into_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::level;

    #[test]
    fn days_take_one_of_five_steps() {
        assert_eq!(level(0, 10), 0);
        assert_eq!(level(1, 10), 1);
        assert_eq!(level(5, 10), 2);
        assert_eq!(level(10, 10), 4);
        assert_eq!(level(3, 0), 0);
    }
}
